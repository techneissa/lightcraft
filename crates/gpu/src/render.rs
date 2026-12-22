//! The GPU renderer: the CPU pipeline's stages, evaluated on the device where a kernel exists and
//! on the CPU otherwise (per-stage hybrid). Stage results stay on the device and are cached per
//! view exactly like [`lightcraft_pipeline::StageCache`] (same keys, see [`lightcraft_pipeline::Plan`]).

mod fork;
pub(crate) use fork::{BOX_DIRECT_MAX, FLUSH_PASSES, JointBand, KeptSpots, clamp_rgb, cpu_spots, joint_halo, linear_on_device};
use fork::{
    Linear, SourceCut, ViewAt, apply_mask_cut, band_rows, can_band, dirty_mask_plan, draft_from, effect_pre, finish_params, fit_on_device,
    frame_fits, linear_or_drafted, over_limit, pack_tex_buf, planes_stage, record_histogram, rect_contains, retouch_effect, sample_stage,
    whole_source,
};
pub use fork::{Want, device_fits, drafts_resampled, linear_stages_made};
mod lens_blur;

use std::sync::{Arc, Mutex, Weak};

use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Orientation;
use lightcraft_pipeline::finish::{FinishParams, FinishParamsInput, MASK_TERMS};
use lightcraft_pipeline::geometry::SampleMode;
use lightcraft_pipeline::local::plane_at;
use lightcraft_pipeline::masks as cpu_masks;
use lightcraft_pipeline::nrc_joint::JointNoise;
use lightcraft_pipeline::spots_keep::{CpuKept, Kept, KeptStore};
use lightcraft_pipeline::{Plan, RenderRequest, Rendered, SourceInfo, local};
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Histogram, Plane, Rgb32f, Rgba8};

use crate::ctx::{Buf, FailKind, Gpu, fail, groups1, groups2};
use crate::params::{DEEP_WRITTEN, Present, finish_block};

/// Device-resident stages of one view, kept next to the CPU [`lightcraft_pipeline::StageCache`]
/// (as its extension). Holds the last two output sizes, like the CPU cache.
#[derive(Default)]
pub struct GpuStages {
    entries: Mutex<Vec<Entry>>,
    /// The uploaded source (a view renders one photo at several sizes).
    source: Mutex<Option<(Weak<Rgb32f>, Arc<Buf>)>>,
    /// The alphas of the last render's masks and the brush parts they were built from.
    alphas: crate::masks::AlphaStore,
    /// The spots of the last renders (`spots_keep`), on the device or (for the scene-linear stage on the CPU) on the
    /// host: a spot edit draws only what it reaches.
    spots: KeptStore<Kept<Buf, Buf>>,
    spots_cpu: KeptStore<CpuKept>,
    /// What the job that showed the last render made of it on the host, by that render's frame number (issue #111).
    pub(crate) host: Mutex<Option<crate::dirty::HostKept>>,
    /// Fork (`fork/perf-decontam-gpu.md`): the decontaminated masks' edges of the last render.
    decontam: crate::decontam::KeptEdges,
    /// The spots finished per scale and the LaMa fills, on the host, shared by every view (issue #176,
    /// `lightcraft_pipeline::spots_scale`).
    spot_finals: lightcraft_pipeline::spots_scale::Shared,
    /// The whole frame's noise model, for every window of it (issue #176).
    noise: lightcraft_pipeline::NoiseMemo,
}

const CAPACITY: usize = 2;

#[derive(Clone)]
struct Entry {
    /// Identifies the source without keeping it alive (a source its owner evicted is freed, and its entries go the next time the cache is looked at).
    src: Weak<Rgb32f>,
    geo: u64,
    sampled: Arc<Buf>,
    lin: Option<(u64, Arc<Buf>)>,
    /// The image after the spots (`spots_keep`) `lin` was made from (issue #111).
    post: std::sync::Weak<Buf>,
    /// The joint colour NR's noise model of the whole frame, keyed by `Plan::noise_key`.
    colour_noise: Option<(u64, JointNoise)>,
    planes: Planes,
    /// The finished render these stages made (issue #111): the next starts from it.
    last: Option<crate::dirty::Last>,
    /// Fork (`fork/perf-portrait-draft.md`): with portrait retouching on, the image before it (`post` then points at its
    /// device buffer), and the boxes the retouching of `lin` may have written (`None`: anywhere; empty without it).
    pre_retouch: Option<crate::pre_retouch::PreRetouch>,
    retouch_boxes: Option<Vec<lightcraft_pipeline::spots_keep::Rect>>,
    /// Issue #372 (`draft_from`): the plan's `shape` and size, and whether `lin` is a full render's image (not one a
    /// draft alone may take), so a draft at another size can be made from it.
    shape: Option<u64>,
    size: (usize, usize),
    full: bool,
    /// Whether this entry is a zoom window (`Frame::view.is_some()`): at most one windowed entry is kept, since a
    /// window drafts at its own size and never reuses another window's `sampled` / `lin` / `planes` on a pan.
    windowed: bool,
}

/// Spatial planes of one linear image (`key` = its `lin_key`), each tagged with its radius.
#[derive(Clone, Default)]
pub(crate) struct Planes {
    pub(crate) key: u64,
    pub(crate) log_l: Option<Arc<Buf>>,
    pub(crate) base: Option<(local::BaseKey, Arc<Buf>)>,
    pub(crate) clarity: Option<(u32, Arc<Buf>)>,
    pub(crate) texture: Option<(u32, Arc<Buf>)>,
    /// Process V3: the sharpening band at the Radius slider's scale.
    pub(crate) sharpen: Option<(u32, Arc<Buf>)>,
    pub(crate) dark: Option<(u32, Arc<Buf>, f32)>,
    pub(crate) chroma: Option<(u32, Arc<Buf>)>,
}

impl GpuStages {
    fn get(&self, src: &Arc<Rgb32f>, geo: u64) -> Option<Entry> {
        self.lock().iter().find(|e| e.geo == geo && std::ptr::eq(e.src.as_ptr(), Arc::as_ptr(src))).cloned()
    }

    fn put(&self, e: Entry) {
        let mut v = self.lock();
        v.retain(|o| !(o.geo == e.geo && std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())));
        if e.windowed {
            v.retain(|o| !o.windowed);
        }
        // (another photo's image before its retouching is of no use to this one's sliders)
        for o in v.iter_mut().filter(|o| !std::ptr::eq(o.src.as_ptr(), e.src.as_ptr())) {
            o.pre_retouch = None;
        }
        v.push(e);
        // (a drag's drafts never push out the full render's image: issue #372)
        while v.len() > CAPACITY {
            let at = draft_from::to_drop(&v);
            v.remove(at);
        }
    }

    fn source(&self, src: &Arc<Rgb32f>, upload: impl FnOnce() -> Buf) -> Arc<Buf> {
        let mut g = self.source.lock().unwrap_or_else(|e| e.into_inner());
        match &*g {
            Some((s, b)) if std::ptr::eq(s.as_ptr(), Arc::as_ptr(src)) => b.clone(),
            _ => {
                *g = None; // free the previous photo's buffer first
                let b = Arc::new(upload());
                *g = Some((Arc::downgrade(src), b.clone()));
                b
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|e| e.src.strong_count() > 0); // entries of a freed source can never hit
        let mut s = self.source.lock().unwrap_or_else(|e| e.into_inner());
        if s.as_ref().is_some_and(|(w, _)| w.strong_count() == 0) {
            *s = None; // free the dead source's device upload
        }
        drop(s);
        g
    }

    /// Number of cached output sizes.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Bytes held: device buffers (each counted once), and the images a loupe job kept on the host with them
    /// (`dirty::keep_host`, issue #111).
    pub fn bytes(&self) -> usize {
        self.parts().total()
    }

    /// Drop everything (e.g. when memory is needed).
    pub fn clear(&self) {
        self.lock().clear();
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.alphas.clear();
        self.decontam.clear();
        self.spots.clear();
        self.spots_cpu.clear();
        self.noise.clear();
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A render in progress: the device and the commands recorded so far. Reading a result back
/// submits everything recorded before it.
pub(crate) struct Cx<'a> {
    pub gpu: &'a Gpu,
    enc: Option<wgpu::CommandEncoder>,
    /// Kernel invocations recorded since the last submit.
    pending: u64,
    /// Compute passes recorded since the last submit, and the most one submission held.
    passes: usize,
    most_passes: usize,
    /// Geometry and resampling workgroups expected, and the counter they update on the device.
    grid_groups: u32,
    completed: Option<Buf>,
    partial_crop: bool,
    /// Buffers shared with other renders that recorded commands read from (the resident grain
    /// tables): kept until those commands are submitted. Declared after `enc`, so an unsubmitted
    /// encoder is dropped before them.
    held: Vec<std::sync::Arc<Buf>>,
}

/// Kernel invocations recorded before a render submits them (under one full-size pass over a
/// 24 MP export, several passes over a preview): no single submission runs long.
const FLUSH_INVOCATIONS: u64 = 16 << 20;

/// Target pixels per dispatch of the resampling and finish stages.
const BAND_PIXELS: usize = 4 << 20;

impl<'a> Cx<'a> {
    pub fn new(gpu: &'a Gpu) -> Cx<'a> {
        Cx {
            gpu,
            enc: Some(gpu.encoder()),
            pending: 0,
            passes: 0,
            most_passes: 0,
            grid_groups: 0,
            completed: None,
            partial_crop: false,
            held: Vec::new(),
        }
    }

    /// Record kernel `name` (see [`Gpu::run`]).
    pub fn run(&mut self, name: &str, p: &[u32], bufs: &[Option<&Buf>], groups: [u32; 3]) {
        // A thin image can fit the buffer limit and still need more groups along
        // one axis than the device supports. A validation error would disable
        // the GPU for every later photo, even those well inside the limits.
        let limit = self.gpu.device.limits().max_compute_workgroups_per_dimension;
        if groups.iter().any(|&n| n > limit) {
            fail(FailKind::Limit, format!("{name} dispatch {groups:?} exceeds the device limit of {limit} groups per axis"));
            return;
        }
        let invocations = groups.iter().map(|g| *g as u64).product::<u64>() * 256;
        if self.pending > 0 && self.pending + invocations > FLUSH_INVOCATIONS {
            self.flush();
        }
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        let completed = self.completed.as_ref().filter(|_| name == "main" || name == crate::decontam::MAIN_DC);
        self.gpu.run(enc, name, p, bufs, groups, completed);
        // every kernel runs 256 invocations per workgroup
        self.pending += invocations;
        self.passes += 1;
        if self.pending >= FLUSH_INVOCATIONS || self.passes >= FLUSH_PASSES {
            self.flush();
        }
    }

    /// Issue #3037: a single full-resolution resample can exceed the submission budget
    /// before `run` gets a chance to flush. Keep each dispatch short and count its tiles:
    /// the finish pass alone cannot tell missing RGB rows from real black pixels. `bufs`: the kernel's bindings but
    /// its last, the counter; the first row of each dispatch goes after `params`.
    fn grid(&mut self, name: &str, params: &[u32], bufs: &[Option<&Buf>], (w, h): (usize, usize)) {
        if w == 0 || h == 0 {
            return;
        }
        let completed = self.completed.take().unwrap_or_else(|| self.zeroed(1));
        let [nx, ny, _] = groups2(w, h, [16, 16]);
        self.grid_groups += nx * ny;
        let rows = (BAND_PIXELS as u32 / 256 / nx).max(1);
        let mut p = params.to_vec();
        p.push(0);
        // Fault injection: the tail of the dispatch silently disappears.
        let end = if self.partial_crop && name == "sample_affine" { ny * 2 / 3 } else { ny };
        for y in (0..end).step_by(rows as usize) {
            p[params.len()] = y * 16;
            let bufs: Vec<Option<&Buf>> = bufs.iter().copied().chain([Some(&completed)]).collect();
            self.run(name, &p, &bufs, [nx, rows.min(end - y), 1]);
        }
        self.completed = Some(completed);
    }

    // White balance has no neighbours. Keep each workgroup on 256 contiguous
    // pixels, including across row boundaries, and count it like a grid tile.
    fn white_balance(&mut self, n: usize, matrix: Option<[[f32; 3]; 3]>, signed: bool, src: &Buf, dst: &Buf) {
        let completed = self.completed.take().unwrap_or_else(|| self.zeroed(1));
        self.grid_groups += n.div_ceil(256) as u32;
        let mut p = vec![n as u32, matrix.is_some() as u32];
        p.extend(matrix.unwrap_or_default().iter().flatten().map(|v| v.to_bits()));
        p.push(u32::from(signed));
        for start in (0..n).step_by(BAND_PIXELS) {
            p.push(start as u32);
            self.run("wb_k", &p, &[Some(src), Some(dst), None, None, Some(&completed)], groups1(BAND_PIXELS.min(n - start)));
            p.pop();
        }
        self.completed = Some(completed);
    }

    /// The finish kernel's `aux` buffer: `aux`, then the crystal grain's tables when it has them
    /// (copied on the GPU from the resident ones, see [`Gpu::grain_tables`]).
    pub fn finish_aux(&mut self, aux: &[f32], grain: Option<&lightcraft_pipeline::finish::GrainModel>) -> Buf {
        let Some(lightcraft_pipeline::finish::GrainModel::Crystal(g)) = grain else { return self.gpu.upload(aux) };
        let tables: usize = g.tile.sats.iter().map(Vec::len).sum();
        let out = self.gpu.buffer(aux.len().saturating_add(tables));
        if !aux.is_empty() && out.raw().size() >= (aux.len() as u64) * 4 {
            self.gpu.queue.write_buffer(out.raw(), 0, bytemuck::cast_slice(aux));
        }
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        self.held.extend(self.gpu.grain_tables(enc, &g.tile, &out, aux.len()));
        out
    }

    /// Submit what is recorded and read back `len` values of `b`.
    pub fn read<T: bytemuck::Pod>(&mut self, b: &Buf, len: usize) -> Vec<T> {
        self.submitted();
        let enc = self.enc.take().unwrap_or_else(|| self.gpu.encoder());
        let out = self.gpu.finish_and_read(enc, b, len);
        self.held.clear();
        out
    }

    /// Submit what is recorded so far without waiting. Renders submit stage by stage and every
    /// [`FLUSH_INVOCATIONS`]: long submissions are what GPU watchdogs reset (Windows TDR, the
    /// i915 hang check; issue #78's iGPU spent seconds on an export recorded as one submission),
    /// and buffers dropped by earlier work become reusable by later work (lower peak memory).
    pub fn flush(&mut self) {
        self.submitted();
        if let Some(enc) = self.enc.take() {
            self.gpu.submit([enc.finish()]);
        }
        self.held.clear();
    }

    /// Submit what is recorded and wait for it: stage timings when profiling, and between the bands of a render that keeps
    /// nothing (`masks::bands`), so what a band let go is freed before the next.
    pub fn sync(&mut self) {
        self.submitted();
        if let Some(enc) = self.enc.take() {
            self.gpu.submit([enc.finish()]);
        }
        self.held.clear();
        let _ = self.gpu.poll(wgpu::PollType::wait_indefinitely());
    }

    /// A zero-filled buffer (the clear is recorded).
    pub fn zeroed(&mut self, len: usize) -> Buf {
        let out = self.gpu.buffer(len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.clear_buffer(out.raw(), 0, None);
        out
    }

    /// A copy of `b` (recorded).
    pub fn copy(&mut self, b: &Buf) -> Buf {
        let out = self.gpu.buffer(b.len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(b.raw(), 0, out.raw(), 0, (b.len * 4) as u64);
        out
    }

    /// `len` values of `b` from `offset` (both in 32-bit words), as a new buffer (recorded).
    pub fn slice(&mut self, b: &Buf, offset: usize, len: usize) -> Buf {
        let out = self.gpu.buffer(len);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(b.raw(), (offset * 4) as u64, out.raw(), 0, (len * 4) as u64);
        out
    }

    /// Copy all of `src` into `dst` at `offset` (32-bit words; recorded).
    pub fn copy_into(&mut self, src: &Buf, dst: &Buf, offset: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_buffer(src.raw(), 0, dst.raw(), (offset * 4) as u64, (src.len * 4) as u64);
    }

    /// Copy `w × h` texels from `b` (rows of `stride` 32-bit texels, a multiple of 64) into
    /// `texture` (recorded).
    pub fn copy_to_texture(&mut self, b: &Buf, stride: usize, texture: &wgpu::Texture, w: usize, h: usize) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: b.raw(),
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((stride * 4) as u32), rows_per_image: Some(h as u32) },
            },
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        );
    }

    /// The rectangle `r` ([x0, y0, x1, y1), in pixels) of `b`, an interleaved RGB image `img_w` pixels
    /// wide, read back (one row copy recorded per row, into a buffer of just the rectangle).
    pub fn read_rect(&mut self, b: &Buf, img_w: usize, r: [usize; 4]) -> Rgb32f {
        let (cw, ch) = (r[2] - r[0], r[3] - r[1]);
        let out = self.gpu.buffer(cw * ch * 3);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        for y in 0..ch {
            let from = (((r[1] + y) * img_w + r[0]) * 3 * 4) as u64;
            enc.copy_buffer_to_buffer(b.raw(), from, out.raw(), (y * cw * 3 * 4) as u64, (cw * 3 * 4) as u64);
        }
        self.read_rgb(&out, cw, ch)
    }

    /// `src`, a compact image of the rectangle `r`, written into `dst`, an interleaved RGB image
    /// `img_w` pixels wide (one row copy recorded per row).
    pub fn write_rect(&mut self, src: &Buf, dst: &Buf, img_w: usize, r: [usize; 4]) {
        let (cw, ch) = (r[2] - r[0], r[3] - r[1]);
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        for y in 0..ch {
            let to = (((r[1] + y) * img_w + r[0]) * 3 * 4) as u64;
            enc.copy_buffer_to_buffer(src.raw(), (y * cw * 3 * 4) as u64, dst.raw(), to, (cw * 3 * 4) as u64);
        }
    }

    pub fn read_rgb(&mut self, b: &Buf, w: usize, h: usize) -> Rgb32f {
        Rgb32f { width: w, height: h, data: self.read(b, w * h * 3) }
    }

    pub fn read_plane(&mut self, b: &Buf, w: usize, h: usize) -> Plane {
        Plane { width: w, height: h, data: self.read(b, w * h) }
    }
}

pub(crate) fn rgb_words(img: &Rgb32f) -> &[f32] {
    bytemuck::cast_slice(&img.data)
}

// ---------------------------------------------------------------------------------------------
// Filters (twins of `lightcraft_raster::blur` / `resample` and `lightcraft_pipeline::local`)

/// Rows each `box_v` thread slides its running sum over (at least; longer for large radii, see
/// [`box_chunk`], so the priming sum stays a small share of the work).
const CHUNK: usize = 16;

/// Rows each `box_v` thread covers for radius `r` (1: it sums each window directly).
pub(crate) fn box_chunk(r: usize) -> usize {
    if r <= BOX_DIRECT_MAX { 1 } else { (2 * r + 1).clamp(CHUNK, 128) }
}

/// One box pass of radius `r` (clamped edges) over a `w × h` image of `nc` interleaved channels,
/// `src → dst`: horizontal or vertical. `y0`: the image's first row in the whole image it was cut from (0 for a whole
/// image), where the vertical pass's runs start.
fn box_pass(cx: &mut Cx<'_>, (horizontal, r): (bool, usize), src: &Buf, dst: &Buf, (w, h): (usize, usize), nc: usize, y0: usize) {
    let chunk = box_chunk(r);
    let phase = (y0 % chunk) as u32;
    let p = [w as u32, h as u32, nc as u32, r as u32, chunk as u32, phase];
    let (k, groups) = match (horizontal, r > BOX_DIRECT_MAX) {
        // (a large radius slides a running sum along runs of `chunk` pixels, as `box_v` does down a column)
        (true, true) => ("box_h_run", groups2(w.div_ceil(chunk), h, [64, 4])),
        (true, false) => ("box_h", groups2(w, h, [64, 4])),
        (false, _) => ("box_v", groups2(w, (h + phase as usize).div_ceil(chunk), [64, 4])),
    };
    cx.run(k, &p, &[Some(src), Some(dst)], groups);
}

/// Gaussian blur of a `w × h` image of `nc` interleaved channels: three box passes each way
/// (`lightcraft_raster::blur::gaussian`).
pub(crate) fn gaussian(cx: &mut Cx<'_>, src: &Buf, w: usize, h: usize, nc: usize, sigma: f32) -> Buf {
    gaussian_at(cx, src, (w, h), nc, sigma, ((w, h), 0))
}

/// [`gaussian`] of a `w × h` cut of a whole image (`whole`: its size and the cut's first row): the radii are the whole
/// image's, and the vertical runs start on its rows.
pub(crate) fn gaussian_at(cx: &mut Cx<'_>, src: &Buf, (w, h): (usize, usize), nc: usize, sigma: f32, whole: ((usize, usize), usize)) -> Buf {
    let ((fw, fh), y0) = whole;
    let Some(radii) = lightcraft_raster::blur::radii_for(sigma, fw, fh) else {
        return cx.copy(src);
    };
    let passes: Vec<(bool, usize)> = radii.iter().map(|r| (true, *r)).chain(radii.iter().map(|r| (false, *r))).filter(|p| p.1 > 0).collect();
    if passes.is_empty() {
        return cx.copy(src);
    }
    // ping-pong between two buffers
    let mut bufs = [cx.gpu.buffer(w * h * nc), cx.gpu.buffer(w * h * nc)];
    for (i, (horizontal, r)) in passes.iter().enumerate() {
        let (out, prev) = (&bufs[i % 2], &bufs[(i + 1) % 2]);
        box_pass(cx, (*horizontal, *r), if i == 0 { src } else { prev }, out, (w, h), nc, y0);
    }
    let last = (passes.len() - 1) % 2;
    let [a, b] = std::mem::replace(&mut bufs, [cx.gpu.buffer(0), cx.gpu.buffer(0)]);
    if last == 0 { a } else { b }
}

/// Resample taps of `lightcraft_raster::resample::resize`, packed for the `resize_*` kernels.
fn taps(src: usize, dst: usize, filter: Filter) -> Vec<u32> {
    pack_taps(&lightcraft_raster::resample::weights(src, dst, filter), 0)
}

/// Taps (first source index and weights, per output index) packed for the `resize_*` kernels, the source indices less
/// `shift` (a cut of the source starting there).
pub(crate) fn pack_taps(w: &[(usize, Vec<f32>)], shift: usize) -> Vec<u32> {
    let mut t = Vec::with_capacity(w.len() * 3);
    let mut weights = Vec::new();
    let base = w.len() * 3;
    for (lo, ws) in w {
        t.extend_from_slice(&[lo.saturating_sub(shift) as u32, ws.len() as u32, (base + weights.len()) as u32]);
        weights.extend(ws.iter().map(|v| v.to_bits()));
    }
    t.extend(weights);
    t
}

/// `lightcraft_raster::resample::resize` of an `nc`-channel image.
pub(crate) fn resize(cx: &mut Cx<'_>, src: &Buf, (sw, sh): (usize, usize), (dw, dh): (usize, usize), nc: usize, filter: Filter) -> Buf {
    let (dw, dh) = (dw.max(1), dh.max(1));
    if (sw, sh) == (dw, dh) {
        return cx.copy(src);
    }
    resize_with(cx, src, (sw, sh), (dw, dh), nc, (&taps(sw, dw, filter), &taps(sh, dh, filter)))
}

/// Resample an `nc`-channel `sw × sh` image to `dw × dh` with packed taps ([`pack_taps`]) across and down.
pub(crate) fn resize_with(
    cx: &mut Cx<'_>,
    src: &Buf,
    (sw, sh): (usize, usize),
    (dw, dh): (usize, usize),
    nc: usize,
    (tx, ty): (&[u32], &[u32]),
) -> Buf {
    let tx = cx.gpu.upload(tx);
    let tmp = cx.gpu.buffer(dw * sh * nc);
    cx.grid("resize_h", &[sw as u32, sh as u32, dw as u32, nc as u32], &[Some(src), Some(&tx), Some(&tmp)], (dw, sh));
    let ty = cx.gpu.upload(ty);
    let out = cx.gpu.buffer(dw * dh * nc);
    cx.grid("resize_v", &[dw as u32, sh as u32, dh as u32, nc as u32], &[Some(&tmp), Some(&ty), Some(&out)], (dw, dh));
    out
}

/// An element-wise kernel of the `map` module over `n` items.
pub(crate) fn map(cx: &mut Cx<'_>, k: &str, n: usize, extra: &[u32], ins: [Option<&Buf>; 3], out: &Buf) {
    let mut p = vec![n as u32];
    p.extend_from_slice(extra);
    cx.run(k, &p, &[ins[0], ins[1], ins[2], Some(out)], groups1(n));
}

/// Self-guided filter of a plane (`local::guided`).
fn guided(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    guided_at(cx, p, (w, h), sigma, eps, ((w, h), 0))
}

/// [`guided`] of a `w × h` cut of a whole image (`whole`, as [`gaussian_at`]).
pub(crate) fn guided_at(cx: &mut Cx<'_>, p: &Buf, (w, h): (usize, usize), sigma: f32, eps: f32, whole: ((usize, usize), usize)) -> Buf {
    let ab = guided_coeffs_at(cx, p, (w, h), sigma, eps, whole);
    let q = cx.gpu.buffer(w * h);
    map(cx, "guided_apply", w * h, &[], [Some(p), Some(&ab), None], &q);
    q
}

/// Blurred (a, b) coefficients, interleaved.
fn guided_coeffs(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    guided_coeffs_at(cx, p, (w, h), sigma, eps, ((w, h), 0))
}

/// [`guided_coeffs`] of a `w × h` cut of a whole image (`whole`, as [`gaussian_at`]).
pub(crate) fn guided_coeffs_at(cx: &mut Cx<'_>, p: &Buf, (w, h): (usize, usize), sigma: f32, eps: f32, whole: ((usize, usize), usize)) -> Buf {
    let n = w * h;
    let pp = cx.gpu.buffer(2 * n);
    map(cx, "guided_pre", n, &[], [Some(p), None, None], &pp);
    let m = gaussian_at(cx, &pp, (w, h), 2, sigma, whole);
    let ab = cx.gpu.buffer(2 * n);
    map(cx, "guided_ab", n, &[eps.to_bits()], [Some(&m), None, None], &ab);
    gaussian_at(cx, &ab, (w, h), 2, sigma, whole)
}

/// Pixels per thread along the pass of `median_h` / `median_v` (`MED_K` in `blur.wgsl`).
const MEDIAN_K: usize = 4;

/// Separable median of a plane (`local::median_hv`).
pub(crate) fn median_hv(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, r: usize) -> Buf {
    if r == 0 || w * h == 0 {
        return cx.copy(p);
    }
    let pr = [w as u32, h as u32, 1, r.min(local::BASE_DETAIL_MAX) as u32];
    let tmp = cx.gpu.buffer(w * h);
    cx.run("median_h", &pr, &[Some(p), Some(&tmp)], groups2(w.div_ceil(MEDIAN_K), h, [16, 16]));
    let out = cx.gpu.buffer(w * h);
    cx.run("median_v", &pr, &[Some(&tmp), Some(&out)], groups2(w, h.div_ceil(MEDIAN_K), [16, 16]));
    out
}

/// The highlights/shadows base (`local::tone_base`; `detail` 0: V1, no detail removal).
fn tone_base(cx: &mut Cx<'_>, l: &Buf, w: usize, h: usize, sigma: f32, detail: usize, keeps_gaps: bool) -> Buf {
    if detail == 0 {
        return guided_fast(cx, l, w, h, sigma, local::BASE_EPS);
    }
    let m = if keeps_gaps { detail_free(cx, l, w, h, detail) } else { median_hv(cx, l, w, h, detail) };
    guided_fast(cx, &m, w, h, sigma, local::BASE_EPS)
}

/// Log luminance without detail finer than `r` px (`local::detail_free`): clamped between its
/// median at `r` and the median of a `local::BASE_COARSE_STEP`× downscaled copy, enlarged.
fn detail_free(cx: &mut Cx<'_>, l: &Buf, w: usize, h: usize, r: usize) -> Buf {
    if r == 0 || w * h == 0 {
        return cx.copy(l);
    }
    let fine = median_hv(cx, l, w, h, r);
    let coarse = coarse_median(cx, l, w, h, r);
    let out = cx.gpu.buffer(w * h);
    map(cx, "clamp_between_k", w * h, &[], [Some(l), Some(&fine), Some(&coarse)], &out);
    out
}

/// The coarse half of [`detail_free`]: the median at `r` of a `local::BASE_COARSE_STEP`× downscaled copy of `l`,
/// enlarged to `w × h`. (Fork: the view's tile redraws, `dirty::planes`, take it whole and cut their tiles from it.)
pub(crate) fn coarse_median(cx: &mut Cx<'_>, l: &Buf, w: usize, h: usize, r: usize) -> Buf {
    let s = local::BASE_COARSE_STEP;
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let lo = resize(cx, l, (w, h), (lw, lh), 1, Filter::Box);
    let lo_median = median_hv(cx, &lo, lw, lh, r);
    resize(cx, &lo_median, (lw, lh), (w, h), 1, Filter::Bilinear)
}

/// Fast guided filter (`local::guided_fast`): coefficients on a subsampled grid.
fn guided_fast(cx: &mut Cx<'_>, p: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    let s = local::guided_fast_step(sigma);
    if s <= 1 {
        return guided(cx, p, w, h, sigma, eps);
    }
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let lo = resize(cx, p, (w, h), (lw, lh), 1, Filter::Box);
    let ab = guided_coeffs(cx, &lo, lw, lh, sigma / s as f32, eps);
    let up = resize(cx, &ab, (lw, lh), (w, h), 2, Filter::Bilinear);
    let q = cx.gpu.buffer(w * h);
    map(cx, "guided_apply", w * h, &[], [Some(p), Some(&up), None], &q);
    q
}

// ---------------------------------------------------------------------------------------------
// Geometry (`Frame::sample`)

/// Integer pixel map `(x, y) → (m0·x + m1·y + m2, m3·x + m4·y + m5)` from an oriented image back
/// to the source of `w × h` (`Image::oriented`: optional horizontal flip, then quarter turns).
pub(crate) fn orient_map(o: Orientation, w: usize, h: usize) -> [i32; 6] {
    let (flip, turns) = o.to_parts();
    let (w, h) = (w as i32, h as i32);
    let mut ops: Vec<fn(i32, i32) -> [i32; 6]> = Vec::new();
    if flip {
        ops.push(|w, _| [-1, 0, w - 1, 0, 1, 0]);
    }
    let cw: fn(i32, i32) -> [i32; 6] = |_, h| [0, 1, 0, -1, 0, h - 1];
    let half: fn(i32, i32) -> [i32; 6] = |w, h| [-1, 0, w - 1, 0, -1, h - 1];
    match turns {
        1 => ops.push(cw),
        2 => ops.push(half),
        3 => {
            ops.push(half);
            ops.push(cw);
        }
        _ => {}
    }
    // compose: T ← T ∘ op, tracking each op's input size
    let mut t = [1, 0, 0, 0, 1, 0];
    let (mut cw_, mut ch_) = (w, h);
    for op in ops {
        let o = op(cw_, ch_);
        t = [
            t[0] * o[0] + t[1] * o[3],
            t[0] * o[1] + t[1] * o[4],
            t[0] * o[2] + t[1] * o[5] + t[2],
            t[3] * o[0] + t[4] * o[3],
            t[3] * o[1] + t[4] * o[4],
            t[3] * o[2] + t[4] * o[5] + t[5],
        ];
        if o[0] == 0 {
            (cw_, ch_) = (ch_, cw_);
        }
    }
    t
}

fn affine_bits(a: &lightcraft_geom::Affine) -> [u32; 6] {
    a.0.map(|v| (v as f32).to_bits())
}

/// The `sample_warp` kernel's parameters (layout documented in `geom.wgsl`).
fn warp_params(
    wp: &lightcraft_pipeline::optics::Warp,
    base: (usize, usize),
    out: (usize, usize),
    o2t: &lightcraft_geom::Affine,
    sx: f64,
    sy: f64,
    cut: [usize; 4],
) -> Vec<u32> {
    let f = |v: f64| (v as f32).to_bits();
    let mut p = vec![base.0 as u32, base.1 as u32, out.0 as u32, out.1 as u32];
    p.extend(affine_bits(o2t));
    p.extend([f(sx), f(sy), f(wp.w), f(wp.h)]);
    let persp = wp.persp != lightcraft_geom::Homography::IDENTITY;
    p.push(persp as u32);
    p.extend(wp.persp_inv.0.map(f));
    p.push(f(wp.k1));
    p.extend(wp.ca.map(f));
    p.push(f(wp.lens_dist));
    let warp = wp.lens.and_then(|l| l.warp);
    p.push(warp.is_some() as u32);
    let w = warp.unwrap_or_default();
    p.extend(w.planes.iter().flatten().map(|v| f(*v)));
    p.extend([f(w.center.x), f(w.center.y), f(w.radius)]);
    p.extend([f(wp.vig_stops), f(wp.vig_power), f(wp.lens_vig)]);
    let vig = wp.lens.and_then(|l| l.vignette);
    p.push(match vig.map(|v| v.k) {
        None => 0,
        Some(lightcraft_develop::VignettePolynomial::Gain(_)) => 1,
        Some(lightcraft_develop::VignettePolynomial::Attenuation { .. }) => 2,
    });
    let v = vig.unwrap_or_default();
    p.extend(v.k.coefficients().map(f));
    p.extend([f(v.center.x), f(v.center.y), f(v.radius)]);
    p.push(wp.per_channel() as u32);
    p.push(wp.has_gain() as u32);
    p.extend([cut[0] as u32, cut[1] as u32, (cut[2] - cut[0]) as u32, (cut[3] - cut[1]) as u32]);
    debug_assert_eq!(p.len(), 69);
    p
}

/// Output rows per block of [`coverage_mask`]; a block is one mask word (32 px) wide. 16 rows measured
/// ~20 % faster than 8 at 6000 × 4000 (fewer interval evaluations, few more edge pixels).
const COVER_ROWS: usize = 16;

/// The largest source (bytes on the device) a view's stages keep uploaded between renders.
const RETAIN_SOURCE_BYTES: usize = 96 << 20;

/// Big sources (or window source cuts) uploaded to the shared copy so far (diagnostics and tests).
static SOURCE_UPLOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The shared device copy of a big photo's source (or, for a zoom window, the sub-rectangle of the
/// original it reads: issue #410). Before and After windows of the same area, or a zoom inside it,
/// reuse it when its rectangle contains theirs; panning outside replaces it with the new cut.
/// Released with the buffer pool when the app idles.
static SHARED_SOURCE: std::sync::Mutex<Option<(std::sync::Weak<Rgb32f>, [usize; 4], Arc<Buf>)>> = std::sync::Mutex::new(None);

fn shared_source(src: &Arc<Rgb32f>, want: [usize; 4], upload: impl FnOnce() -> Buf) -> (Arc<Buf>, [usize; 4]) {
    let mut g = SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((weak, held, buf)) = &*g
        && weak.upgrade().is_some_and(|s| Arc::ptr_eq(&s, src))
        && rect_contains(*held, want)
    {
        return (buf.clone(), *held);
    }
    // the previous photo's or window's copy goes first
    *g = None;
    SOURCE_UPLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let buf = Arc::new(upload());
    // a failed upload's buffer holds zeros: this render falls back, and no other may reuse it
    if crate::ctx::failed() {
        return (buf, want);
    }
    *g = Some((Arc::downgrade(src), want, buf.clone()));
    (buf, want)
}

/// Free the shared big source (see [`shared_source`]).
pub(crate) fn release_shared_source() {
    *SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Device bytes of the shared big source, 0 when there is none.
pub(crate) fn shared_source_bytes() -> usize {
    SHARED_SOURCE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |(_, _, b)| b.len * 4)
}

pub(crate) fn source_uploads() -> u64 {
    SOURCE_UPLOADS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The reference framing decision ([`Warp::covers`](lightcraft_pipeline::optics::Warp::covers)) for every
/// output pixel, one bit per pixel, rows padded to 32-bit words. Blocks of 32 × [`COVER_ROWS`] pixels whose
/// interval bounds place them clearly inside or outside the image are filled at once
/// ([`Warp::block_coverage`](lightcraft_pipeline::optics::Warp::block_coverage), the same formulas evaluated
/// with outward-rounded intervals); only blocks near the image edge evaluate each pixel. Same bits as
/// evaluating every pixel.
/// Pixel `(x, y)` of the `w × h` output is `(x + offset[0], y + offset[1])` of `o2t`'s (a window of a larger output).
fn coverage_mask(wp: &lightcraft_pipeline::optics::Warp, o2t: &lightcraft_geom::Affine, (w, h): (usize, usize), offset: [usize; 2]) -> Vec<u32> {
    let [ox, oy] = offset;
    let words = w.div_ceil(32);
    let mut coverage = vec![0u32; words * h];
    if words == 0 {
        return coverage;
    }
    lightcraft_raster::par_rows(&mut coverage, words * COVER_ROWS, |band, rows| {
        let y0 = band * COVER_ROWS;
        let y1 = y0 + rows.len() / words;
        for word in 0..words {
            let (x0, x1) = (word * 32, (word * 32 + 32).min(w));
            let full = if x1 - x0 == 32 { u32::MAX } else { (1u32 << (x1 - x0)) - 1 };
            let block = wp.block_coverage(o2t, x0 + ox, x1 + ox, y0 + oy, y1 + oy);
            for (y, row) in (y0..y1).zip(rows.chunks_exact_mut(words)) {
                let Some(bits) = row.get_mut(word) else { continue };
                *bits = match block {
                    Some(true) => full,
                    Some(false) => 0,
                    None => (x0..x1).filter(|&x| wp.covers(o2t, x + ox, y + oy)).fold(0, |b, x| b | 1 << (x - x0)),
                };
            }
        }
    });
    coverage
}

/// Resample the source into the output frame (`Frame::sample`), reading from the uploaded cut
/// `held_raw` of `src` (which contains `cut.raw`). May return the source buffer itself when the
/// frame is the identity.
fn sample(
    cx: &mut Cx<'_>,
    src: &Arc<Rgb32f>,
    (src_buf, held_raw): (Arc<Buf>, [usize; 4]),
    plan: &Plan<'_>,
    sp: &lightcraft_pipeline::geometry::SamplePlan,
    cut: &SourceCut,
) -> Arc<Buf> {
    let (w, h) = (plan.w, plan.h);
    let fr = &plan.frame;
    let (oriented, held_oriented) = if fr.orient == Orientation::Normal {
        (src_buf, held_raw)
    } else {
        let [ox0, oy0, ox1, oy1] = cut.oriented;
        let (cow, coh) = (ox1 - ox0, oy1 - oy0);
        let (hsw, hsh) = (held_raw[2] - held_raw[0], held_raw[3] - held_raw[1]);
        let m = orient_map(fr.orient, src.width, src.height);
        let m_cut = [
            m[0],
            m[1],
            m[0] * ox0 as i32 + m[1] * oy0 as i32 + m[2] - held_raw[0] as i32,
            m[3],
            m[4],
            m[3] * ox0 as i32 + m[4] * oy0 as i32 + m[5] - held_raw[1] as i32,
        ];
        let out = cx.gpu.buffer(cow * coh * 3);
        let mut p = vec![hsw as u32, hsh as u32, cow as u32, coh as u32];
        p.extend(m_cut.map(|v| v as u32));
        cx.grid("orient", &p, &[Some(&src_buf), Some(&out), None, None], (cow, coh));
        (Arc::new(out), cut.oriented)
    };
    let (base, (bw, bh), held_base) = match (sp.prefilter, &cut.prefilter_weights) {
        (Some(d), Some((wx, wy))) => {
            let [bx0, by0, bx1, by1] = cut.base;
            let (cbw, cbh) = (bx1 - bx0, by1 - by0);
            let [hox0, hoy0, hox1, hoy1] = held_oriented;
            let how = hox1 - hox0;
            // Slice to only the oriented rows the vertical taps read, so `resize_h` doesn't filter unused rows
            let [_, oy0, _, oy1] = cut.oriented;
            let (src_rows, src_h, y_shift) = if oy0 > hoy0 || oy1 < hoy1 {
                let rows = oy1 - oy0;
                let sliced = cx.slice(&oriented, (oy0 - hoy0) * how * 3, rows * how * 3);
                (Arc::new(sliced), rows, oy0)
            } else {
                (oriented, hoy1 - hoy0, hoy0)
            };
            let tx = pack_taps(&wx[bx0..bx1], hox0);
            let ty = pack_taps(&wy[by0..by1], y_shift);
            (Arc::new(resize_with(cx, &src_rows, (how, src_h), (cbw, cbh), 3, (&tx, &ty))), d, cut.base)
        }
        _ => (oriented, (sp.ow, sp.oh), held_oriented),
    };
    let [hbx0, hby0, hbx1, hby1] = held_base;
    let (hbw, hbh) = (hbx1 - hbx0, hby1 - hby0);
    // A window maps its pixel (x, y) through the whole frame's output → oriented mapping at (x + ox, y + oy), so
    // its f32 sample positions round as the whole render's do: the window's own mapping (the same one, translated)
    // rounds differently, a level off here and there (#410 audit).
    let (o2t_at, offset) = match fr.view {
        Some(v) => (v.whole(fr).out_to_oriented(v.full_w as usize, v.full_h as usize), [v.x as usize, v.y as usize]),
        None => (fr.out_to_oriented(w, h), [0, 0]),
    };
    let mut affine = |xf: &lightcraft_geom::Affine| {
        let out = if cx.partial_crop { cx.zeroed(w * h * 3) } else { cx.gpu.buffer(w * h * 3) };
        let mut p = vec![bw as u32, bh as u32, w as u32, h as u32];
        p.extend(affine_bits(xf));
        p.extend([hbx0 as u32, hby0 as u32, hbw as u32, hbh as u32]);
        p.extend(offset.map(|v| v as u32));
        cx.grid("sample_affine", &p, &[Some(&base), Some(&out), None, None], (w, h));
        Arc::new(out)
    };
    let scaled = lightcraft_geom::Affine::scale(sp.sx, sp.sy) * o2t_at;
    match (&sp.mode, fr.warp.as_ref()) {
        (SampleMode::Copy, _) => {
            debug_assert_eq!(held_base, [0, 0, bw, bh]);
            base
        }
        // (`sample_plan`'s affine is `scale(sx, sy) · out_to_oriented`; a warp is planned only when there is one,
        // and without it the same mapping is affine)
        (SampleMode::Affine(_), _) | (SampleMode::Warp(_), None) => affine(&scaled),
        (SampleMode::Warp(_), Some(wp)) => {
            let out = cx.gpu.buffer(w * h * 3);
            let mut p = warp_params(wp, (bw, bh), (w, h), &o2t_at, sp.sx, sp.sy, held_base);
            p.extend(offset.map(|v| v as u32));
            // f32 rounding can cross a source edge. Keep the reference f64
            // framing decision in a bit mask; color sampling stays on the GPU.
            let coverage = cx.gpu.upload(&coverage_mask(wp, &o2t_at, (w, h), offset));
            // (fork, `fork/retouch-reshape.md`: Face Reshape's grid; without one the kernel reads the zeroed dummy)
            let field = wp.reshape.as_ref().map(|f| cx.gpu.upload(&f.gpu_table()));
            cx.grid("sample_warp", &p, &[Some(&base), Some(&out), Some(&coverage), field.as_ref()], (w, h));
            Arc::new(out)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The render

/// CPU copies made along the way (for stages that still run on the CPU).
#[derive(Default)]
pub(crate) struct Host {
    sampled: Option<Rgb32f>,
    pub(crate) lin: Option<Arc<Rgb32f>>,
    pub(crate) log_l: Option<Arc<Plane>>,
}

impl Host {
    fn mask_guide(&mut self, cx: &mut Cx<'_>, lin: &Buf, log_l: &Buf, w: usize, h: usize) -> (&Rgb32f, &Plane) {
        let img = self.lin.get_or_insert_with(|| Arc::new(cx.read_rgb(lin, w, h)));
        let l = self.log_l.get_or_insert_with(|| Arc::new(cx.read_plane(log_l, w, h)));
        (img, l)
    }
}

pub(crate) fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIGHTCRAFT_PROFILE").is_some())
}

/// A finished render on the window's device, ready to draw: an `Rgba8Unorm` texture (the 8-bit
/// output, sRGB-curve encoded, as egui's own textures) that never went through host memory.
#[derive(Clone, Debug)]
pub struct DisplayFrame {
    pub texture: wgpu::Texture,
    pub width: usize,
    pub height: usize,
}

/// What a render produced: pixels in host memory, or (asked for with `display` and possible) a
/// texture on the window's device plus the histogram.
pub enum Output {
    Image(Rendered),
    Display {
        frame: DisplayFrame,
        histogram: Histogram,
    },
    /// The alphas of the visible masks (see [`Want::MaskPlanes`]).
    Masks(lightcraft_pipeline::masks::PlanesOut),
    /// Pixels, and the same picture fitted to the size asked for ([`Want::ImageFit`]) when that was made on the device.
    ImageFit(Rendered, Option<Rgba8>),
}

/// Whether a render of this plan can end in a texture instead of a readback: the device is the
/// window's, nothing is drawn over the image on the CPU (overlays) or cut from it (a window that
/// spots grew), and the texture fits the device.
fn can_display(gpu: &Gpu, plan: &Plan<'_>, req: &RenderRequest) -> bool {
    let max = gpu.device.limits().max_texture_dimension_2d as usize;
    gpu.window && req.overlay == lightcraft_pipeline::Overlay::None && plan.keep.is_none() && plan.w <= max && plan.h <= max && plan.w * plan.h > 0
}

/// Render on `gpu`, reusing `stages` (if given; when `read_only`, stages are read without
/// mutating them — e.g. `Slot::BrushFull` sharing `Slot::Main`'s stages). With `display`, into a
/// texture when [`can_display`]. `None` (or a result the caller discards) when the render failed:
/// the reason is recorded with [`crate::ctx::fail`].
#[allow(clippy::too_many_arguments)]
pub fn render(
    gpu: &Gpu,
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<(&GpuStages, bool)>,
    fault: Option<crate::Fault>,
    want: Want<'_>,
) -> Option<Output> {
    let _in_flight = InFlight::new(&RENDERS);
    let read_stages = stages.map(|(c, _)| c);
    let read_only = stages.is_some_and(|(_, ro)| ro);
    let write_stages = read_stages.filter(|_| !read_only);
    let mut t = profiling().then(std::time::Instant::now);
    // Each stage is submitted on its own; under `LIGHTCRAFT_PROFILE` also waited for, so the
    // timings are real.
    let lap = |what: &str, t: &mut Option<std::time::Instant>, cx: &mut Cx<'_>| match t {
        Some(t) => {
            cx.sync();
            let (peak, now) = crate::ctx::take_peak();
            eprintln!("  gpu {what}: {:.1} ms (device buffers: peak {} MB, now {} MB)", t.elapsed().as_secs_f64() * 1e3, peak >> 20, now >> 20);
            *t = std::time::Instant::now();
        }
        None => cx.flush(),
    };
    whole_source(src)?;
    let mut plan = lightcraft_pipeline::plan_kept(src, info, s, req, read_stages.map(|g| &g.spot_finals.0));
    let (w, h) = (plan.w, plan.h);
    let Some(n) = w.checked_mul(h).filter(|n| n.checked_mul(12).is_some()) else {
        fail(FailKind::Limit, format!("{w}×{h} output is too large"));
        return None;
    };
    let _limit = match fault {
        Some(crate::Fault::Limit(bytes)) => Some(crate::ctx::LimitOverride::new(bytes)),
        _ => None,
    };
    // (a render that keeps nothing and draws no overlay takes its masks band by band, `masks::bands`)
    let banded_masks = stages.is_none() && !matches!(want, Want::MaskPlanes(_)) && req.overlay == lightcraft_pipeline::Overlay::None;
    if !frame_fits(gpu, &plan, req, banded_masks) {
        if !banded_masks || !can_band(&plan) {
            return over_limit(gpu, &plan);
        }
        return banded(gpu, src, info, &plan, req, fault).map(Output::Image);
    }
    let cached = read_stages.and_then(|c| c.get(src, plan.geo));
    // a drag's draft takes the linear image a full render kept, or one made from it (issue #372)
    let larger = draft_from::adopt(write_stages, src, &mut plan, cached.as_ref());
    let plan = plan;
    let s = &*plan.settings;
    // the view's last render at this size, when this one differs from it only in its spots, retouching or masks (issues #111, #416)
    if !read_only {
        crate::dirty::note_frame(None);
    }
    let rest = read_stages
        // (a dropped dispatch, or a device failing elsewhere, may: they fail an incremental render too, and the checks
        // must catch them)
        .filter(|_| fault.is_none_or(|f| matches!(f, crate::Fault::DropWork | crate::Fault::BrokenElsewhere)))
        .filter(|_| !matches!(want, Want::MaskPlanes(_)))
        .map(|_| crate::dirty::Rest::of(info, &plan, req));
    let (rest, rest_masks) = rest.map(|(r, m)| (Arc::new(r), m)).unzip();
    let start = cached.as_ref().and_then(|e| e.last.clone()).filter(|l| rest.as_deref() == Some(&*l.rest));
    if profiling() {
        eprintln!("  gpu dirty: {}", crate::dirty::why(rest.as_deref(), cached.as_ref().and_then(|e| e.last.as_ref())));
    }
    let mut host = Host::default();
    let mut cx = Cx::new(gpu);
    let windowed = plan.frame.view.is_some();
    if cached.is_none()
        && windowed
        && larger.is_none()
        && let Some(c) = write_stages
    {
        // Release the previous zoom window's buffers BEFORE `lap("plan")` flushes `RETIRED` into
        // the pool, so stage 1+ reuse them immediately instead of holding two windows at once.
        c.drop_windowed(plan.geo);
    }
    cx.partial_crop = fault == Some(crate::Fault::PartialCrop);
    lap("plan", &mut t, &mut cx);

    // 1. geometry (on the CPU when the needed source cut exceeds the device's buffer limit)
    let sampled = match &cached {
        Some(e) => e.sampled.clone(),
        None => sample_stage(&mut cx, src, &plan, write_stages, windowed, &mut host),
    };
    lap("sample", &mut t, &mut cx);

    // 2. white balance, defringe, spots, noise reduction
    let at = ViewAt { stages: write_stages, read_stages, src, cached: cached.as_ref(), start: start.as_ref() };
    let Linear { lin, tiles: t_lin, post, colour_noise, pre_retouch, retouch_boxes } =
        linear_or_drafted(&mut cx, (&at, larger.as_ref()), &sampled, info, &plan, &mut host);
    lap("wb/nr", &mut t, &mut cx);
    // (a Portrait slider's ⌥-drag map retouches the image before the step again: the one kept on the device)
    let effect_pre = effect_pre(&mut cx, req.overlay, pre_retouch.as_ref(), &plan);

    // 3. spatial planes (`t_planes`: the output tiles whose linear image or planes changed from `start`'s)
    let (planes, prep, t_planes) = planes_stage(&mut cx, &at, (&lin, t_lin.as_ref()), &plan, req);
    lap("planes", &mut t, &mut cx);
    let edge_boxes = retouch_boxes.clone();
    // (a full render's image: a draft's never is, unless it took the full render's own; a draft drawn afresh at its size
    // runs no LaMa fill, and later drafts are made only from a full render's)
    let full = plan.lin_key == plan.full_keys.lin
        && (!plan.draft
            || cached.as_ref().is_some_and(|e| e.full && e.lin.as_ref().is_some_and(|(k, b)| *k == plan.lin_key && Arc::ptr_eq(b, &lin))));
    // A concurrent view must not reuse these stages before finish verifies their workgroup count.
    let mut entry = write_stages.map(|c| {
        // Preserve `last` across `Want::MaskPlanes` (`Alpha` / `RegionAlpha` overlay jobs) so the
        // view's next stroke still finds the finished render it starts from.
        let keep_last = matches!(want, Want::MaskPlanes(_)).then(|| cached.as_ref().and_then(|e| e.last.clone())).flatten();
        let lin = Some((plan.lin_key, lin.clone()));
        let entry = Entry {
            src: Arc::downgrade(src),
            geo: plan.geo,
            sampled: sampled.clone(),
            lin,
            post,
            colour_noise,
            planes,
            last: keep_last,
            pre_retouch,
            retouch_boxes,
            shape: plan.shape,
            size: (w, h),
            full,
            windowed,
        };
        (c, entry)
    });
    let mut verified = || {
        if let Some((c, e)) = entry.take() {
            c.put(e);
        }
    };

    // 4. masks
    let images = crate::masks::Images { lin: &lin, sampled: &sampled, prep: &prep };
    if let Want::MaskPlanes(ask) = want {
        let out = crate::masks::cut::want_planes(
            &mut cx,
            &images,
            &plan,
            &mut host,
            read_stages.map(|c| (&c.alphas, src)),
            (Arc::as_ptr(src) as usize, !read_only),
            ask,
        );
        // (no finish kernel checks these)
        cx.grid_ran()?;
        verified();
        lap("masks", &mut t, &mut cx);
        return Some(Output::Masks(out));
    }
    let visible_masks: Vec<&lightcraft_develop::Mask> = s.masks.iter().filter(|m| m.renders()).collect();
    let (t_out, mask_cut, mask_patches) = dirty_mask_plan(start.as_ref(), t_planes, &visible_masks, &plan, req);
    let deep = req.depth != lightcraft_pipeline::OutputDepth::U8;
    let mask_target = crate::masks::cut::MaskTarget { cut: mask_cut, patches: &mask_patches, read_only };
    let (bands, masks, terms) =
        crate::masks::bands::stage(&mut cx, &images, &plan, &mut host, read_stages.map(|c| (&c.alphas, src)), (&want, req), mask_target);
    lap("masks", &mut t, &mut cx);
    // fork (`fork/perf-decontam-gpu.md`): the decontaminated masks' edges, after the alphas
    let edge_lin = crate::decontam::Lin { buf: &lin, boxes: edge_boxes.as_deref() };
    let kept_edges = write_stages.map(|c| (&c.decontam, src));
    let (masks, dc, edges) =
        crate::masks::bands::edges(&mut cx, (&plan, &images), bands.as_ref(), (masks, &terms), &edge_lin, &mut host, kept_edges)?;

    // 5. per-pixel stage
    let fp = finish_params(&plan, info, req, prep.air);
    let present = Present {
        clarity: prep.clarity.is_some(),
        texture: prep.texture.is_some(),
        sharpen: prep.sharpen.is_some(),
        sharpen_off: if prep.texture.is_some() && prep.sharpen.is_some() { n } else { 0 },
        dark: prep.dark.is_some(),
        // (a render with masks: their alphas are whole, or each band's / dirty cut's)
        chroma: !terms.is_empty() && prep.chroma.is_some(),
    };
    let tex_buf = pack_tex_buf(&mut cx, &prep, n);
    let (p, aux) = finish_block(&fp, &terms, &present, deep, cx.grid_groups);
    let (p, aux) = crate::decontam::describe(p, aux, &dc.desc);
    if crate::ctx::failed() {
        return None; // a malformed parameter block failed the render: the CPU fallback redoes it
    }
    let aux = cx.finish_aux(&aux, fp.grain.as_ref());
    // the last output where only `t_out` changes (issues #111, #416; never a float render: its output is three words a pixel,
    // and `Rest` holds the request, so a float render never starts from an 8-bit one); else cleared, so that work which
    // never ran cannot pass for an image (see the check below)
    // (nor when a decontaminated edge was estimated again: what it changes reaches past the tiles that changed)
    let from = start.as_ref().zip(t_out.as_ref()).filter(|_| !deep).filter(|_| !dc.fresh);
    let out = Arc::new(match from {
        Some((l, _)) => cx.copy(&l.out),
        None => cx.zeroed(if deep { 3 * n } else { n }),
    });
    if fault == Some(crate::Fault::Validation) {
        cx.rejected_dispatch(&aux, &out);
    }
    // in bands of rows: each dispatch (and submission) stays short on a slow GPU
    let y0_at = crate::params::index("Y0").unwrap_or(0);
    let x0_at = crate::params::index("X0").unwrap_or(0);
    let groups_at = crate::params::index("GRID_GROUPS").unwrap_or(0);
    let mut p = p;
    if bands.is_none() {
        apply_mask_cut(&mut p, w, h, mask_cut);
    }
    let whole = [[0, 0, w, h]];
    let rects = from.map_or_else(|| whole.to_vec(), |(_, tiles)| tiles.rects());
    if from.is_some() {
        // the copied output is written everywhere: cleared where this render writes, so that work which never runs
        // there still fails the checks below (and the display's)
        for r in &rects {
            crate::dirty::cut::clear_rect(&mut cx, 1, &out, w, r);
        }
    }
    if write_stages.is_some() {
        crate::dirty::note_tiles(from.map_or_else(|| crate::dirty::Tiles::all((w, h)).len(), |(_, tiles)| tiles.count()));
    }
    if profiling() && read_stages.is_some() {
        let all = crate::dirty::Tiles::all((w, h)).len();
        eprintln!(
            "  gpu tiles: {} of {all} (linear {:?}, start {}, mask_rows {}/{h})",
            from.map_or(all, |(_, t)| t.count()),
            t_lin.as_ref().map(|t| t.count()),
            start.is_some(),
            mask_cut.rows
        );
    }
    let run = |cx: &mut Cx<'_>, p: &mut [u32], masks: Option<&Buf>, r: &[usize; 4]| {
        let rw = r[2].saturating_sub(r[0]);
        let rows = (BAND_PIXELS / rw.max(1) / 16 * 16).max(16); // whole workgroups: bands never overlap
        for y0 in (r[1]..r[3]).step_by(rows) {
            p[y0_at] = y0 as u32;
            p[x0_at] = r[0] as u32;
            // (masks evaluated band by band resample too: what was expected so far)
            p[groups_at] = cx.grid_groups;
            cx.run(
                dc.entry(),
                p,
                &[
                    Some(&lin),
                    Some(&prep.log_l),
                    Some(&prep.base),
                    prep.clarity.as_deref(),
                    tex_buf.as_deref(),
                    prep.dark.as_deref(),
                    masks,
                    Some(&aux),
                    Some(&out),
                ],
                groups2(rw, rows.min(r[3] - y0), [16, 16]),
            );
        }
    };
    if fault != Some(crate::Fault::DropWork) {
        let whole = (masks.as_deref(), rects.as_slice());
        crate::masks::bands::per_pixel(&mut cx, (bands.as_ref(), edges.as_ref()), (&plan, &images), &mut host, whole, &mut p, run)?;
    }
    if deep {
        let rendered = deep_output(read_samples(&mut cx, &out, n, None)?, &plan, req);
        lap("finish + readback (deep)", &mut t, &mut cx);
        if rendered.is_some() {
            verified();
        }
        return rendered.map(Output::Image);
    }
    // what to keep for the next render, once this one is known to be good
    let keep_last = || {
        let (Some(c), Some(rest), Some(masks)) = (write_stages, rest.clone(), rest_masks.clone()) else { return };
        let frame = crate::dirty::next_frame();
        let air = prep.air.to_bits();
        c.set_last(src, plan.geo, crate::dirty::Last { rest, lin_key: plan.lin_key, out: out.clone(), frame, air, masks });
        let changed =
            from.filter(|_| plan.keep.is_none() && req.overlay == lightcraft_pipeline::Overlay::None).map(|(l, _)| (l.frame, rects.clone()));
        crate::dirty::note_frame(Some(crate::dirty::FrameNote { frame, changed }));
    };
    // (recorded before the readback below, which submits it)
    let fitted = match want {
        Want::ImageFit(max) if plan.keep.is_none() && req.overlay == lightcraft_pipeline::Overlay::None => fit_on_device(&mut cx, &out, (w, h), max),
        _ => None,
    };
    if let Want::Display { fit, curves } = want
        && can_display(gpu, &plan, req)
    {
        let shown = to_texture(&mut cx, &out, (w, h), req.display.as_ref(), fit, curves);
        if shown.is_some() {
            verified();
            keep_last();
        }
        return shown.map(|(frame, histogram)| Output::Display { frame, histogram });
    }
    // the alpha a mask overlay shows: copied out before the readback below submits
    let overlay_mask = req.overlay.mask(s).map(|m| {
        let list = s.masks.iter().filter(|m| m.renders());
        match (list.map(|m| m.id).position(|id| id == m.id), masks.as_deref()) {
            (Some(mi), Some(all)) => Ok(cx.slice(all, mi * n, n)),
            _ => Err(m),
        }
    });
    // every visible mask's alpha, for `Overlay::AllMasks` (one tint over all masks at once).
    // The masks buffer holds each visible mask's alpha back-to-back in the same `list` order the
    // single-mask overlay uses, so read the whole buffer back in ONE GPU->CPU transfer and split it
    // on the CPU, instead of one synchronous readback per mask (which stalls the pipeline N times).
    let all_overlay_alphas: Option<Vec<Plane>> = if matches!(req.overlay, lightcraft_pipeline::Overlay::AllMasks { .. }) {
        masks.as_deref().map(|all| {
            let list: Vec<_> = s.masks.iter().filter(|m| m.renders()).collect();
            if list.is_empty() {
                return Vec::new();
            }
            let raw: Vec<f32> = cx.read(all, n * list.len());
            let mut alphas = Vec::with_capacity(list.len());
            for mi in 0..list.len() {
                let s = mi * n;
                alphas.push(Plane { width: w, height: h, data: raw[s..s + n].to_vec() });
            }
            alphas
        })
    } else {
        None
    };
    let image = Rgba8 { width: w, height: h, data: read_pixels(&mut cx, &out, n, None)? };
    lap("finish + readback", &mut t, &mut cx);
    let region = plan.keep.map_or((0, 0, w, h), |k| (k.x, k.y, k.w, k.h));
    let histogram = histogram(&mut cx, &out, w, region, None);
    lap("histogram", &mut t, &mut cx);
    nonblank(&histogram, n)?;
    verified();
    keep_last();
    let mut image = image;
    let overlay_mask = overlay_mask.map(|r| match r {
        Ok(b) => cx.read_plane(&b, w, h),
        Err(m) => cpu_overlay_mask(&mut cx, &lin, &prep, &plan, &mut host, m),
    });
    // a sharpening view: the detail planes this render sharpened with
    let overlay_mask = overlay_mask.or_else(|| {
        req.overlay.reads_detail().then(|| {
            let l = host.log_l.get_or_insert_with(|| Arc::new(cx.read_plane(&prep.log_l, w, h))).clone();
            let v3 = plan.settings.process >= lightcraft_develop::Process::V3.version();
            let band = if v3 { prep.sharpen.as_deref() } else { prep.texture.as_deref() };
            let band = band.map(|b| cx.read_plane(b, w, h));
            lightcraft_pipeline::visualize::sharpen_plane(req.overlay, &plan.settings, &l, band.as_ref(), plan.px_per_long, plan.detail_scale)
        })?
    });
    let overlay_mask = overlay_mask.or_else(|| retouch_effect(req.overlay, src, effect_pre.as_ref(), info, &plan));
    lightcraft_pipeline::visualize::apply(&mut image, req.overlay, &plan, overlay_mask.as_ref(), all_overlay_alphas.as_deref());
    // spots grew the window the render worked on: cut it back to the request
    if let Some(k) = plan.keep {
        image = image.crop(k.x, k.y, k.w, k.h);
    }
    let rendered = Rendered { image, histogram, deep: None };
    let Some((buf, (fw, fh))) = fitted else { return Some(Output::Image(rendered)) };
    let data: Vec<[u8; 4]> = cx.read(&buf, fw * fh);
    if crate::ctx::failed() {
        return None;
    }
    Some(Output::ImageFit(rendered, Some(Rgba8 { width: fw, height: fh, data })))
}

// The output was cleared. A missing marker means a driver silently dropped
// work (#78). Reject the whole render as soon as one band fails.
fn read_pixels(cx: &mut Cx<'_>, out: &Buf, n: usize, band: Option<Band>) -> Option<Vec<[u8; 4]>> {
    let pixels = cx.read(out, n);
    written(unwritten(&pixels), n, band)?;
    Some(pixels)
}

fn read_samples(cx: &mut Cx<'_>, out: &Buf, n: usize, band: Option<Band>) -> Option<Vec<f32>> {
    let words = cx.read::<u32>(out, n * 3);
    let missing = words.as_chunks::<3>().0.iter().filter(|p| p.iter().any(|v| v & DEEP_WRITTEN == 0)).count();
    written(missing, n, band)?;
    Some(words.into_iter().map(|v| f32::from_bits(v & !DEEP_WRITTEN)).collect())
}

/// The rows of a `width`×`height` frame that one banded readback covers.
#[derive(Clone, Copy)]
struct Band {
    y: usize,
    rows: usize,
    width: usize,
    height: usize,
}

fn written(unwritten: usize, n: usize, band: Option<Band>) -> Option<()> {
    if crate::ctx::failed() {
        return None;
    }
    if unwritten > 0 {
        let what = match band.filter(|b| b.rows < b.height) {
            Some(b) => format!("{unwritten} of {n} pixels unwritten in rows {}..{} of the {}×{} image", b.y, b.y + b.rows, b.width, b.height),
            None => format!("{unwritten} of {n} pixels unwritten"),
        };
        fail(FailKind::Incomplete, format!("the GPU returned an incomplete image ({what})"));
        return None;
    }
    Some(())
}

fn nonblank(histogram: &Histogram, n: usize) -> Option<()> {
    // An entirely black result (upstream work that did not run would give that too): redo it on
    // the CPU, which costs time only for the rare photo that really is black.
    if n >= 4096 && [&histogram.r, &histogram.g, &histogram.b].iter().all(|c| c.first() == Some(&histogram.total)) {
        fail(FailKind::Blank, "the GPU result is entirely black; rendering it on the CPU to be sure".into());
        return None;
    }
    Some(())
}

/// The finish stage of [`banded`]. The photo-wide coordinate system, curves and grain tables stay fixed across
/// storage bands; only the storage's size and its first frame row change.
struct Finish {
    /// Texture and sharpening planes are both bound, one after the other.
    two_details: bool,
    params: Vec<u32>,
    aux: Buf,
    deep: bool,
    width: usize,
}

struct FinishInputs<'a> {
    lin: &'a Buf,
    log_l: &'a Buf,
    base: &'a Buf,
    clarity: Option<&'a Buf>,
    tex: Option<&'a Buf>,
    dark: Option<&'a Buf>,
    masks: Option<&'a Buf>,
}

impl Finish {
    fn new(
        cx: &mut Cx<'_>,
        plan: &Plan<'_>,
        info: &SourceInfo,
        req: &RenderRequest,
        air: f32,
        terms: &[[f32; MASK_TERMS]],
        present: &Present,
    ) -> Option<Self> {
        let fp = finish_params(plan, info, req, air);
        let deep = req.depth != lightcraft_pipeline::OutputDepth::U8;
        let (p, aux) = finish_block(&fp, terms, present, deep, cx.grid_groups);
        if crate::ctx::failed() {
            return None; // a malformed parameter block failed the render: the CPU fallback redoes it
        }
        let aux = cx.finish_aux(&aux, fp.grain.as_ref());

        if crate::ctx::failed() {
            return None;
        }
        Some(Self { two_details: present.texture && present.sharpen, params: p, aux, deep, width: plan.w })
    }

    fn dispatch(&mut self, cx: &mut Cx<'_>, inputs: &FinishInputs<'_>, band: std::ops::Range<usize>, fault: Option<crate::Fault>) -> Option<Buf> {
        let (w, h, deep) = (self.width, band.len(), self.deep);
        let n = w * h;
        // cleared, so that work which never ran cannot pass for an image (see the check below)
        let out = cx.zeroed(if deep { 3 * n } else { n });
        if fault == Some(crate::Fault::Validation) {
            cx.rejected_dispatch(&self.aux, &out);
        }
        // in bands of rows: each dispatch (and submission) stays short on a slow GPU
        let rows = (BAND_PIXELS / w.max(1) / 16 * 16).max(16); // whole workgroups: bands never overlap
        let y0_at = crate::params::index("Y0").unwrap_or(0);
        let p = &mut self.params;
        p[crate::params::index("H")?] = h as u32;
        p[crate::params::index("BAND_Y")?] = band.start as u32;
        // (every packed plane is a band's pixels long: the masks' and the sharpening's after the texture's)
        p[crate::params::index("MASK_N")?] = n as u32;
        if self.two_details {
            p[crate::params::index("SHARP_OFF")?] = n as u32;
        }
        for y0 in (0..h).step_by(rows).filter(|_| fault != Some(crate::Fault::DropWork)) {
            p[y0_at] = y0 as u32;
            cx.run(
                "main",
                p,
                &[
                    Some(inputs.lin),
                    Some(inputs.log_l),
                    Some(inputs.base),
                    inputs.clarity,
                    inputs.tex,
                    inputs.dark,
                    inputs.masks,
                    Some(&self.aux),
                    Some(&out),
                ],
                groups2(w, rows.min(h - y0), [16, 16]),
            );
        }

        Some(out)
    }
}

/// Offsets are in f32 words. Each readback completes before these bindings are refilled.
fn write_band(gpu: &Gpu, dst: &Buf, offset: usize, data: &[f32]) -> Option<()> {
    let bytes = bytemuck::cast_slice(data);
    let size = wgpu::BufferSize::new(bytes.len() as u64)?;
    let Some(mut view) = gpu.queue.write_buffer_with(dst.raw(), offset as u64 * 4, size) else {
        fail(FailKind::OutOfMemory, "out of device memory staging an export band".into());
        return None;
    };
    view.copy_from_slice(bytes);
    Some(())
}

#[cfg(test)]
thread_local! {
    static BAND_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A render whose buffers are larger than the device takes, finished on it in bands of rows.
/// Keep filters, global statistics and mask evaluation on the whole photo.
/// Only the pointwise finish is independent of neighbouring rows. Read each
/// band before allocating the next so device storage stays bounded.
fn banded(gpu: &Gpu, src: &Rgb32f, info: &SourceInfo, plan: &Plan<'_>, req: &RenderRequest, fault: Option<crate::Fault>) -> Option<Rendered> {
    let mut cx = Cx::new(gpu);
    let (w, h) = (plan.w, plan.h);
    // The mask terms and optional planes are known before evaluating any
    // pixels. Bind the actual tables once so a device limit rejects this
    // path before the CPU has run noise reduction and the other filters.
    // (in the order `prepare_for_finish` puts the masks: the photo's, then Relight's)
    let list: Vec<&lightcraft_develop::Mask> = plan.settings.masks.iter().filter(|m| m.renders()).collect();
    let terms = crate::masks::terms(plan, &list, &lightcraft_pipeline::relight::masks(plan));
    let planes = local::plane_sigmas(&plan.settings, plan.px_per_long, plan.detail_scale, req.quality, plan.lr_tone);
    let present = Present {
        clarity: planes.clarity.is_some(),
        texture: planes.texture.is_some(),
        sharpen: planes.sharpen.is_some(),
        // (set for each band, `Finish::dispatch`)
        sharpen_off: 0,
        dark: planes.dark.is_some(),
        chroma: !terms.is_empty() && planes.chroma.is_some(),
    };
    // the largest binding is the image, or every mask's alpha and the chromaticity after them
    let stride = (terms.len() + if present.chroma { 3 } else { 0 }).max(3);
    let rows = ((gpu.limit() / 4 / stride as u64 / w.max(1) as u64) as usize).min((BAND_PIXELS / w.max(1)).max(1));
    if rows == 0 {
        return over_limit(gpu, plan);
    }
    let mut finish = Finish::new(&mut cx, plan, info, req, 0., &terms, &present)?;
    #[cfg(test)]
    BAND_PREPARATIONS.set(BAND_PREPARATIONS.get() + 1);
    let p = lightcraft_pipeline::prepare_for_finish(src, info, plan, req);
    if p.masks.len() != terms.len() {
        fail(FailKind::Limit, format!("{} masks prepared for {} in the finish stage", p.masks.len(), terms.len()));
        return None;
    }
    // Only airlight depends on the prepared photo. Use the gain resolved
    // by FinishParams, including any changes from the selected profile.
    let gain = f32::from_bits(finish.params[crate::params::index("GAIN")?]);
    finish.params[crate::params::index("AIR_PRE")?] = p.air.to_bits();
    finish.params[crate::params::index("AIR")?] = (p.air * gain).to_bits();
    // Allocate once. Dropping fresh uploads after each readback would fill
    // the device pool with buffers the next upload never uses.
    let cap = rows * w;
    let lin = gpu.buffer(3 * cap);
    let log_l = gpu.buffer(cap);
    let base = (!Arc::ptr_eq(&p.log_l, &p.base)).then(|| gpu.buffer(cap));
    let clarity = present.clarity.then(|| gpu.buffer(cap));
    let dark = present.dark.then(|| gpu.buffer(cap));
    let detail = usize::from(present.texture) + usize::from(present.sharpen);
    let tex = (detail > 0).then(|| gpu.buffer(cap * detail));
    let masks = (!terms.is_empty()).then(|| gpu.buffer(cap * (terms.len() + if present.chroma { 3 } else { 0 })));
    let inputs = FinishInputs {
        lin: &lin,
        log_l: &log_l,
        base: base.as_ref().unwrap_or(&log_l),
        clarity: clarity.as_ref(),
        tex: tex.as_ref(),
        dark: dark.as_ref(),
        masks: masks.as_ref(),
    };
    let mut pixels = Vec::new();
    let mut samples = Vec::new();
    if finish.deep {
        samples.reserve_exact(3 * w * h);
    } else {
        pixels.reserve_exact(w * h);
    }
    for y in (0..h).step_by(rows) {
        let height = rows.min(h - y);
        let range = y * w..(y + height) * w;
        let n = range.len();
        write_band(gpu, &lin, 0, bytemuck::cast_slice(&p.img.data[range.clone()]))?;
        write_band(gpu, &log_l, 0, &p.log_l.data[range.clone()])?;
        if let Some(b) = &base {
            write_band(gpu, b, 0, &p.base.data[range.clone()])?;
        }
        if let Some((b, plane)) = clarity.as_ref().zip(p.clarity_blur.as_ref()) {
            write_band(gpu, b, 0, &plane.data[range.clone()])?;
        }
        if let Some((b, plane)) = dark.as_ref().zip(p.dark.as_ref()) {
            write_band(gpu, b, 0, &plane.data[range.clone()])?;
        }
        // The last band can be shorter. The shader uses its actual pixel
        // count as the stride of every packed plane.
        if let Some(b) = &tex {
            for (i, plane) in p.texture_blur.iter().chain(&p.sharpen_blur).enumerate() {
                write_band(gpu, b, i * n, &plane.data[range.clone()])?;
            }
        }
        if let Some(b) = &masks {
            let mut alpha = vec![0.0; n];
            for (i, m) in p.masks.iter().enumerate() {
                // (an alpha is held for its bounds: 0 around them)
                alpha.fill(0.0);
                for (row, out) in alpha.chunks_exact_mut(w).enumerate() {
                    if let Some((x, v)) = m.alpha.row(y + row)
                        && let Some(out) = out.get_mut(x..x + v.len())
                    {
                        out.copy_from_slice(v);
                    }
                }
                write_band(gpu, b, i * n, &alpha)?;
            }
            if let Some(c) = &p.chroma_blur {
                write_band(gpu, b, terms.len() * n, bytemuck::cast_slice(&c.data[range]))?;
            }
        }
        // Exercise the partial-result case on injected failures, after earlier bands succeeded.
        let last_fault = fault.filter(|_| y + height == h);
        let out = finish.dispatch(&mut cx, &inputs, y..y + height, last_fault)?;
        let band = Some(Band { y, rows: height, width: w, height: h });
        if finish.deep {
            samples.extend(read_samples(&mut cx, &out, n, band)?);
        } else {
            pixels.extend(read_pixels(&mut cx, &out, n, band)?);
        }
    }
    drop(p);
    if finish.deep {
        return deep_output(samples, plan, req);
    }
    let image = Rgba8 { width: w, height: h, data: pixels };
    let image = match plan.keep {
        Some(k) => image.crop(k.x, k.y, k.w, k.h),
        None => image,
    };
    let histogram = Histogram::of_srgb8(&image);
    nonblank(&histogram, w * h)?;
    Some(Rendered { image, histogram, deep: None })
}

/// Assemble the validated float samples in output space, then check the
/// whole image for black (a single all-black band is perfectly valid).
fn deep_output(samples: Vec<f32>, plan: &Plan<'_>, req: &RenderRequest) -> Option<Rendered> {
    use lightcraft_pipeline::{DeepImage, DeepSamples};
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let deep = DeepImage { width: w, height: h, space: req.space, samples: DeepSamples::F32(samples) };
    let deep = match plan.keep {
        Some(k) => deep.crop(k.x, k.y, k.w, k.h),
        None => deep,
    };
    let image = deep.to_rgba8();
    let histogram = Histogram::of_srgb8(&image);
    nonblank(&histogram, n)?;
    Some(Rendered { image, histogram, deep: Some(deep) })
}

/// The finished output `out` (`w × h` packed RGBA8) as a texture on the device, with its sRGB
/// histogram; the same checks as a readback (every pixel written, not entirely black), done on
/// the device in a single 4 KiB readback: only the histogram and unwritten count come back.
/// Optionally shrinks `out` on the device to fit `fit` (Lanczos3) and applies matrix/TRC display
/// `curves` before copying into the texture.
fn to_texture(
    cx: &mut Cx<'_>,
    out: &Buf,
    (w, h): (usize, usize),
    display: Option<&lightcraft_pipeline::DisplaySpace>,
    fit: Option<(usize, usize)>,
    curves: Option<&[[u8; 256]; 3]>,
) -> Option<(DisplayFrame, Histogram)> {
    let n = w * h;
    let unwritten = cx.zeroed(1);
    cx.run("unwritten", &[n as u32], &[Some(out), None, Some(&unwritten)], groups1(n));
    let bins = cx.zeroed(4 * Histogram::BINS + 2);
    record_histogram(cx, out, w, (0, 0, w, h), display, &bins);
    cx.copy_range(&unwritten, 0, &bins, 4 * Histogram::BINS + 1, 1);
    // Record the optional Lanczos fit, curve LUT / row padding, and texture copy in the same
    // submission as `unwritten` + `histogram` so the GPU runs them back to back with no bubble.
    let fitted = fit.and_then(|max| fit_on_device(cx, out, (w, h), max));
    let (src_buf, tw, th) = match &fitted {
        Some((b, (fw, fh))) => (b, *fw, *fh),
        None => (out, w, h),
    };
    let stride = tw.next_multiple_of(64);
    let padded = (stride != tw || curves.is_some()).then(|| {
        let b = cx.gpu.buffer(stride * th);
        let mut p = Vec::with_capacity(if curves.is_some() { 196 } else { 4 });
        p.extend_from_slice(&[tw as u32, th as u32, stride as u32, curves.is_some() as u32]);
        if let Some(tabs) = curves {
            for tab in tabs {
                for &chunk in tab.as_chunks::<4>().0 {
                    p.push(u32::from_le_bytes(chunk));
                }
            }
        }
        cx.run("pad_rows", &p, &[Some(src_buf), Some(&b), None], groups2(tw, th, [16, 16]));
        b
    });
    let texture = cx.gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lightcraft view"),
        size: wgpu::Extent3d { width: tw as u32, height: th as u32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        // (COPY_SRC: a screenshot or a test can read it back)
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    cx.copy_to_texture(padded.as_ref().unwrap_or(src_buf), stride, &texture, tw, th);
    let v: Vec<u32> = cx.read(&bins, 4 * Histogram::BINS + 2);
    written(v.get(4 * Histogram::BINS + 1).copied().unwrap_or(0) as usize, n, None)?;
    let histogram = histogram_from_words(&v);
    nonblank(&histogram, n)?;
    Some((DisplayFrame { texture, width: tw, height: th }, histogram))
}

/// Pixels whose alpha is not 255 (cheap: no early exit, so it vectorizes).
fn unwritten(data: &[[u8; 4]]) -> usize {
    data.chunks(4096).filter(|c| c.iter().fold(255u8, |a, p| a & p[3]) != 255).map(|c| c.iter().filter(|p| p[3] != 255).count()).sum()
}

/// The white-balanced, retouched image before noise reduction, drawing only the spots an edit reaches when `kept` (the
/// view's last spots) allows; with what to keep for the next render, and what the spots redrew (issue #111).
fn linear(
    cx: &mut Cx<'_>,
    sampled: &Buf,
    info: &SourceInfo,
    plan: &Plan<'_>,
    host: &mut Host,
    kept: (Option<&Kept<Buf, Buf>>, Option<&CpuKept>),
) -> (Buf, KeptSpots, Option<crate::dirty::Redone>) {
    let mut keep: KeptSpots = (None, None);
    let mut redone = None;
    let (w, h) = (plan.w, plan.h);
    let s = &*plan.settings;
    let img = if lightcraft_pipeline::lin_needs_cpu_stage(info, s) || cpu_spots(plan) {
        // the camera's local tone mapping (ProRAW gain table, a per-photo option), Convert Negative, or a spot with no
        // GPU kernel (LaMa, Content-Aware, a shaped spot: `spots::drawn_on_cpu`): the whole scene-linear stage on the CPU
        // (portrait retouching included, fork `fork/retouch-foundation.md`)
        let mut img = match host.sampled.take() {
            Some(i) => i,
            None => cx.read_rgb(sampled, w, h),
        };
        keep.1 = lightcraft_pipeline::spots_keep::lin_cpu(&mut img, info, plan, kept.1);
        cx.gpu.upload(rgb_words(&img))
    } else {
        let (img, k, r) = linear_on_device(cx, sampled, info, plan, kept.0);
        keep.0 = k;
        redone = r;
        img
    };
    (img, keep, redone)
}

/// Lens Blur (global or a mask's) of the noise-reduced image: on the device, or on the CPU when a mask it needs reads
/// the image or the device lacks the memory (`lens_blur::blur`).
/// (A render with it never starts from the view's last one: `dirty::eligible`.)
fn lens_blur(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>) -> Buf {
    let s = &*plan.settings;
    if !lightcraft_pipeline::lens_blur::renders(s, lightcraft_pipeline::masks::max_masks(&plan.frame, plan.w, plan.h)) {
        return img;
    }
    device_lens_blur(cx, img, plan).unwrap_or_else(|original| host_lens_blur(cx, &original, plan))
}

/// The linear image is private until it enters the cache. A single pass can overwrite it
/// after preflight. For a stack, preserve the original so a later image-dependent mask
/// can replay the whole stack on the CPU without applying earlier passes twice.
fn device_lens_blur(cx: &mut Cx<'_>, mut img: Buf, plan: &Plan<'_>) -> Result<Buf, Buf> {
    if lightcraft_pipeline::lens_blur::needs_image(plan) {
        return Err(img);
    }
    let mut original = None;
    let supported = lightcraft_pipeline::lens_blur::for_each_blur(plan, |coc, radius, boost, origin| {
        if original.is_none() && lightcraft_pipeline::lens_blur::multiple_passes(plan) {
            original = Some(cx.copy(&img));
        }
        let retained = original.as_ref().map_or(0, |copy: &Buf| copy.len);
        lens_blur::blur(cx, &mut img, (plan.w, plan.h, retained), coc, radius, boost, origin)
    });
    if supported { Ok(img) } else { Err(original.unwrap_or(img)) }
}

fn host_lens_blur(cx: &mut Cx<'_>, img: &Buf, plan: &Plan<'_>) -> Buf {
    let (w, h) = (plan.w, plan.h);
    let s = &*plan.settings;
    let mut host_img = cx.read_rgb(img, w, h);
    lightcraft_pipeline::lens_blur::apply_with(&mut host_img, s, &plan.frame, plan.px_per_long, plan.mattes.as_deref(), plan.lens_subject.as_deref());
    cx.gpu.upload(rgb_words(&host_img))
}

/// Defringe (`optics::defringe`) of the white-balanced image.
fn defringe(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>) -> Buf {
    use lightcraft_pipeline::optics;
    let Some(dp) = optics::defringe_params(&plan.settings, plan.px_per_long / optics::DEFRINGE_REF_LONG) else { return img };
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let lab = cx.gpu.buffer(n * 3);
    map(cx, "fringe_lab", n, &[], [Some(&img), None, None], &lab);
    // the lightness channel, then its min and max around each pixel
    let l = cx.gpu.buffer(n);
    map(cx, "subsample", n, &[3], [Some(&lab), None, None], &l);
    // (a radius past the image reads the same pixels as one at its size)
    let r = dp.radius.min(w.max(h)) as u32;
    let filtered = |cx: &mut Cx<'_>, max: u32| {
        let tmp = cx.gpu.buffer(n);
        cx.run("minmax", &[w as u32, h as u32, r, 0, max], &[Some(&l), Some(&tmp)], groups2(w, h, [16, 16]));
        let out = cx.gpu.buffer(n);
        cx.run("minmax", &[w as u32, h as u32, r, 1, max], &[Some(&tmp), Some(&out)], groups2(w, h, [16, 16]));
        out
    };
    let (lo, hi) = (filtered(cx, 0), filtered(cx, 1));
    // the kernel writes only the pixels it changes
    let out = cx.copy(&img);
    let p = [dp.purple.0, dp.purple.1, dp.green.0, dp.green.1, dp.purple_strength, dp.green_strength].map(f32::to_bits);
    map(cx, "fringe_apply", n, &p, [Some(&lab), Some(&lo), Some(&hi)], &out);
    out
}

/// One spot of the spot removal (`spots::apply`) on `img` in place, reading the image as the earlier spots left it
/// (`spots_keep` draws them in order).
pub(crate) fn draw_spot(cx: &mut Cx<'_>, img: &Buf, plan: &Plan<'_>, spot: &lightcraft_develop::Spot) {
    use lightcraft_pipeline::spots;
    let (w, h) = (plan.w, plan.h);
    // (a hidden spot draws nothing: `DevelopSettings::effective` already leaves it out of a render)
    if !spot.hidden {
        let method = spots::HealMethod::of(&plan.settings);
        if method == spots::HealMethod::Pinned {
            // process V14's heal (a membrane solve per spot) has no kernel yet: the spot runs on the CPU on the rectangle
            // it reads, the only part of the image that crosses to the host and back
            let Some(l) = spots::layout(spot, &plan.frame, w, h, plan.px_per_long) else { return };
            let Some(&first) = l.pts.first() else { return };
            lightcraft_pipeline::spots_keep::note_spot();
            let offset = match l.offset {
                Some(o) => o,
                None => auto_source(cx, img, w, h, first, l.r),
            };
            let r = spots::spot_reads(&l, offset, method, w, h);
            let mut crop = cx.read_rect(img, w, r);
            let (bx, by, bw, bh) = (l.bx, l.by, l.bw, l.bh);
            let shaped = lightcraft_pipeline::spot_area::alpha(spot, &plan.frame, w, h, (bx, by, bw, bh), l.r, l.inner, l.opacity);
            spots::apply_spot(&mut crop, (r[0], r[1]), l, offset, method, shaped.as_deref(), plan.black);
            // only the spot's box changed
            let mut words = Vec::with_capacity(bw * bh * 3);
            for y in by..by + bh {
                let row = ((y - r[1]) * crop.width + (bx - r[0])) * 3;
                words.extend_from_slice(&rgb_words(&crop)[row..row + bw * 3]);
            }
            let up = cx.gpu.upload(&words);
            cx.write_rect(&up, img, w, [bx, by, bx + bw, by + bh]);
            return;
        }
        let Some(l) = spots::layout(spot, &plan.frame, w, h, plan.px_per_long) else { return };
        let Some(&first) = l.pts.first() else { return };
        lightcraft_pipeline::spots_keep::note_spot();
        let offset = match l.offset {
            Some(o) => o,
            None => auto_source(cx, img, w, h, first, l.r),
        };
        let pts = cx.gpu.upload(&l.pts.iter().flat_map(|p| [p.0, p.1]).collect::<Vec<f32>>());
        let nb = l.bw * l.bh;
        let (al, sp, df, wt) = (cx.gpu.buffer(nb), cx.gpu.buffer(3 * nb), cx.gpu.buffer(3 * nb), cx.gpu.buffer(nb));
        let mut p = vec![w as u32, h as u32, l.bx as u32, l.by as u32, l.bw as u32, l.bh as u32, l.pts.len() as u32];
        p.extend([l.r, l.inner, l.opacity, offset.0, offset.1].map(f32::to_bits));
        p.push(l.heal as u32);
        let groups = groups2(l.bw, l.bh, [16, 16]);
        cx.run("spot_prep", &p, &[Some(img), Some(&pts), Some(&al), Some(&sp), Some(&df), Some(&wt)], groups);
        // Heal: the tone correction is the masked difference's normalized blur
        let blurred = l.heal.then(|| {
            let sigma = (l.r * 0.6).max(1.0);
            (gaussian(cx, &df, l.bw, l.bh, 3, sigma), gaussian(cx, &wt, l.bw, l.bh, 1, sigma))
        });
        let (bd, bm) = blurred.as_ref().map_or((&df, &wt), |(d, m)| (d, m));
        cx.run("spot_apply", &p, &[Some(img), Some(&pts), Some(&al), Some(&sp), Some(bd), Some(bm)], groups);
    }
}

/// `spots::auto_source` on the device: every candidate scored at once, the 48 scores read back.
fn auto_source(cx: &mut Cx<'_>, img: &Buf, w: usize, h: usize, target: (f32, f32), r: f32) -> (f32, f32) {
    use lightcraft_pipeline::spots;
    let cands = spots::candidates(r);
    let mut data: Vec<f32> = cands.iter().flat_map(|d| [d.0, d.1]).collect();
    data.extend(spots::ring_dirs().iter().flat_map(|d| [d.0, d.1]));
    let pts = cx.gpu.upload(&data);
    let [around, within] = spots::score_radii(r);
    let mut p = vec![w as u32, h as u32];
    p.extend([target.0, target.1].iter().chain(&around).chain(&within).map(|v| v.to_bits()));
    let scores = cx.gpu.buffer(cands.len());
    cx.run("spot_score", &p, &[Some(img), Some(&pts), Some(&scores), None, None, None], [cands.len().div_ceil(64) as u32, 1, 1]);
    let scores: Vec<f32> = cx.read(&scores, cands.len());
    spots::rank(&cands, &scores).first().copied().unwrap_or_else(|| spots::fallback_source(r))
}

fn histogram_from_words(v: &[u32]) -> Histogram {
    let part = |k: usize| v.get(k * Histogram::BINS..(k + 1) * Histogram::BINS).map_or_else(|| vec![0; Histogram::BINS], <[u32]>::to_vec);
    // (SDR bins: an HDR edit's histogram is made after the render, `media::develop`)
    Histogram {
        r: part(0),
        g: part(1),
        b: part(2),
        luma: part(3),
        total: v.get(4 * Histogram::BINS).copied().unwrap_or(0),
        hdr: None,
        hdr_union: None,
    }
}

/// The output's histogram (`Histogram::of_srgb8` of the `region` x, y, w, h of the `w`-wide
/// packed RGBA8 `out`, on the same sampling grid), counted on the device.
fn histogram(
    cx: &mut Cx<'_>,
    out: &Buf,
    w: usize,
    region: (usize, usize, usize, usize),
    display: Option<&lightcraft_pipeline::DisplaySpace>,
) -> Histogram {
    let bins = cx.zeroed(4 * Histogram::BINS + 1);
    record_histogram(cx, out, w, region, display, &bins);
    let v: Vec<u32> = cx.read(&bins, 4 * Histogram::BINS + 1);
    histogram_from_words(&v)
}

/// Noise reduction (`local::denoise`). `colour_noise`: the whole frame's noise model for the joint colour
/// NR (`lightcraft_pipeline::colour_noise`); `None`: measured on `img`.
/// Signed samples (`Plan::signed_nr`) are clamped to black after it, or before it for a fast draft, whose blur works on
/// each pixel's own chromaticity (`lightcraft_pipeline::render`'s order).
pub(crate) fn denoise(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>, colour_noise: Option<&JointNoise>) -> Buf {
    if !plan.signed_nr {
        return reduce_noise(cx, img, plan, colour_noise);
    }
    let img = if lightcraft_pipeline::draft_fast_colour_nr(plan) { clamp_rgb(cx, &img, plan.w * plan.h) } else { img };
    let out = reduce_noise(cx, img, plan, colour_noise);
    clamp_rgb(cx, &out, plan.w * plan.h)
}

fn reduce_noise(cx: &mut Cx<'_>, img: Buf, plan: &Plan<'_>, colour_noise: Option<&JointNoise>) -> Buf {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let (lum, col) = local::nr_params(&plan.settings, plan.detail_scale);
    let mut img = img;
    if let Some(nr) = lum {
        let l = cx.gpu.buffer(n);
        // (the guide of the clamped pixel: `local::apply_luminance`)
        map(cx, "log_lum_pos_k", n, &[], [Some(&img), None, None], &l);
        let f = guided(cx, &l, w, h, nr.sigma, nr.eps);
        let out = cx.gpu.buffer(n * 3);
        map(cx, "nr_lum", n, &[nr.k.to_bits(), nr.contrast.to_bits()], [Some(&img), Some(&l), Some(&f)], &out);
        img = out;
    }
    if col.is_some() && local::joint_colour_nr(&plan.settings) && !lightcraft_pipeline::draft_fast_colour_nr(plan) {
        let Some(p) = local::nrc_params(&plan.settings, plan.detail_scale) else { return img };
        let s = &plan.settings.detail;
        let (detail, amount) = ((s.nr_color_detail / 100.0) as f32, (s.nr_color / 100.0) as f32);
        if let Some(out) = color_nr_joint(cx, &img, w, h, &p, detail, amount, colour_noise) {
            return out;
        }
        // too small for the noise samples, or not even one band fits the device: this step on the CPU
        let mut host = cx.read_rgb(&img, w, h);
        let mut d = (*plan.settings).clone();
        d.detail.nr_luminance = 0.0;
        local::denoise(&mut host, &d, plan.detail_scale, colour_noise);
        return cx.gpu.upload(rgb_words(&host));
    }
    if let Some(nr) = col {
        let chroma = cx.gpu.buffer(n * 3);
        map(cx, "chroma_k", n, &[], [Some(&img), None, None], &chroma);
        let b = gaussian(cx, &chroma, w, h, 3, nr.sigma);
        let out = cx.gpu.buffer(n * 3);
        map(cx, "nr_col", n, &[nr.t.to_bits()], [Some(&img), Some(&chroma), Some(&b)], &out);
        img = out;
    }
    img
}

/// Run a `nrcj.wgsl` kernel on `n` items with inputs `a`, `b` and output `out`.
pub(crate) fn nrcj(cx: &mut Cx<'_>, k: &str, n: usize, p: &[u32], a: &Buf, b: Option<&Buf>, out: &Buf) {
    cx.run(k, p, &[Some(a), b, Some(out)], groups1(n));
}

/// Device memory left aside when the joint NR plans its bands from the free memory (the rest of the
/// render, the display, other programs).
const VRAM_RESERVE: u64 = 384 << 20;

/// Renders on the device right now ([`render`]). An export batch renders photos side by side: while one
/// plans its noise reduction bands, each of the others may still allocate the buffers of its other stages.
static RENDERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held while a noise reduction plans its bands and runs them: two plans made at once from the same free
/// memory would together ask for more than there is.
static BANDS: Mutex<()> = Mutex::new(());

/// Counts a render while it lives. The guard test has its own counter.
struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> InFlight<'a> {
    fn new(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The band budget from the device memory free right now and our own pooled buffers (which we reuse), less
/// [`VRAM_RESERVE`] for each render on the device (this one's other stages and every other render's).
fn band_budget_from(free: u64, pooled: u64, renders: usize) -> usize {
    let reserve = VRAM_RESERVE.saturating_mul(renders.max(1) as u64);
    free.saturating_add(pooled).saturating_sub(reserve) as usize
}

/// The joint colour noise reduction (`lightcraft_pipeline::nrc_joint`) on the GPU, the same steps as the
/// CPU: only the noise samples are read back (the noise model is fitted on the CPU, by the same code).
/// Large images are filtered in horizontal bands whose halo covers every step's reach, so each kept pixel
/// gets the whole-image result; the noise model is the whole image's, or `frame_noise` (the whole frame's,
/// for a window). `None` when the image is too small for the noise samples (the caller falls back to the CPU).
#[allow(clippy::too_many_arguments)]
fn color_nr_joint(
    cx: &mut Cx<'_>,
    img: &Buf,
    w: usize,
    h: usize,
    p: &local::NrcParams,
    detail: f32,
    amount: f32,
    frame_noise: Option<&JointNoise>,
) -> Option<Buf> {
    use lightcraft_pipeline::nrc_joint;
    let strength = nrc_joint::strength(amount);
    let brake = nrc_joint::speck_brake(amount);
    if w < 3 || h < 3 {
        return None;
    }
    if strength <= 0.0 {
        return Some(cx.copy(img));
    }
    let n = w * h;
    let started = profiling().then(std::time::Instant::now);
    let mut noise = match frame_noise {
        Some(noise) => *noise,
        None => {
            // noise samples of the whole image: same pixels as the CPU, fitted by the same code
            let stride = nrc_joint::noise_sample_stride(n);
            let count = n.div_ceil(stride);
            let smp = cx.gpu.buffer(11 * count);
            nrcj(cx, "nrcj_samples", count, &[count as u32, w as u32, h as u32, stride as u32], img, None, &smp);
            let raw: Vec<f32> = cx.read(&smp, 11 * count);
            drop(smp);
            if let Some(t) = started {
                eprintln!("  gpu joint samples + read: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            }
            let samples: Vec<nrc_joint::NoiseSample> = raw
                .as_chunks::<11>()
                .0
                .iter()
                .filter(|s| s[0] == 1.0 && s.iter().all(|v| v.is_finite()))
                .map(|s| (s[1], [[s[2], s[3], s[4]], [s[5], s[6], s[7]], [s[8], s[9], s[10]]]))
                .collect();
            nrc_joint::noise_from_samples(samples)
        }
    };
    noise.tolerance = nrc_joint::tolerance(detail);
    if let Some(t) = started {
        eprintln!("  gpu joint noise model: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
    let sigma = p.passes.last().map_or(0.0, |q| q.sigma);
    let plan = nrc_joint::scale_plan(sigma, w, h);
    let halo = joint_halo(&plan);
    // Memory: the whole output (3 values per pixel) is held besides the input; a band then holds about
    // 12 values per pixel (guide 3, two chroma buffers 2 + 2, paths 2, weights 2; up to 12 while the
    // speck brake and the guide run). The budget for both together is `band_budget_from` the device memory
    // free right now (where the driver can be asked, `crate::vram`); else the app's band share (`band_rows`).
    // One band plan at a time (`BANDS`), held until the bands are done. PROTOTYPE: `NRV2_GPU_BAND_MB` overrides it.
    // (free memory asked before the lock: the first question for a device waits for the driver)
    let free = crate::vram::free_bytes(&cx.gpu.info);
    let _bands = BANDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixed = std::env::var("NRV2_GPU_BAND_MB").ok().and_then(|v| v.parse::<usize>().ok()).map(|mb| mb << 20);
    let renders = RENDERS.load(std::sync::atomic::Ordering::Relaxed);
    let measured = free.map(|free| band_budget_from(free, crate::ctx::memory().pooled, renders));
    let share = usize::try_from(crate::ctx::BAND_BUDGET.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(usize::MAX);
    // no band may exceed the device's largest buffer either (3 values per pixel are the largest)
    let limit_rows = (cx.gpu.limit() as usize / (12 * w)).max(1);
    let rows = band_rows(fixed.or(measured), share, w, h, halo).min(limit_rows);
    if profiling() {
        eprintln!(
            "  gpu joint budget: {} MB ({}, {renders} render(s) on the device), bands of {} of {h} rows",
            fixed.or(measured).unwrap_or(share) >> 20,
            if fixed.is_some() {
                "NRV2_GPU_BAND_MB"
            } else if measured.is_some() {
                "free device memory"
            } else {
                "the app's band share"
            },
            rows.min(h)
        );
    }
    let core = if rows >= h {
        h
    } else if rows > 2 * halo {
        rows - 2 * halo
    } else {
        // not even one band with its halo fits: this stage runs on the CPU (the rest of the render stays here)
        return None;
    };
    let out = cx.gpu.buffer(3 * n);
    let multi_band = core < h;
    let mut y0 = 0;
    while y0 < h {
        let y1 = (y0 + core).min(h);
        let (b0, b1) = if core >= h { (0, h) } else { (y0.saturating_sub(halo), (y1 + halo).min(h)) };
        let filtered = joint_band_inner(cx, &JointBand { img, w, b0, bh: b1 - b0, noise: &noise, brake, plan: &plan }, multi_band);
        let kept = (y1 - y0) * w;
        nrcj(cx, "nrcj_recon", kept, &[kept as u32, strength.to_bits(), (y0 * w) as u32, (b0 * w) as u32], img, Some(&filtered), &out);
        drop(filtered);
        // wait between bands on multi-band renders so the driver frees each band's buffers before
        // the next allocates (4 GB GPUs); single-band renders fit in budget and avoid the stall
        if multi_band {
            cx.sync();
        } else {
            cx.flush();
        }
        y0 = y1;
    }
    Some(out)
}

/// The filtered chroma pairs of rows `b.b0 .. b.b0 + b.bh` of `b.img`, treated as an image of their own.
pub(crate) fn joint_band(cx: &mut Cx<'_>, b: &JointBand<'_>) -> Buf {
    joint_band_inner(cx, b, true)
}

fn joint_band_inner(cx: &mut Cx<'_>, b: &JointBand<'_>, sync_each: bool) -> Buf {
    let JointBand { img, w, b0, bh, noise, brake, plan } = *b;
    let n = w * bh;
    let mut np = vec![n as u32, w as u32, bh as u32];
    np.extend(noise.model.alpha.iter().chain(&noise.model.beta).chain(&noise.ymax).map(|v| v.to_bits()));
    np.push(noise.tolerance.to_bits());
    let mut yuv = cx.gpu.buffer(3 * n);
    nrcj(cx, "nrcj_yuv", n, &[n as u32, (b0 * w) as u32], img, None, &yuv);
    if brake.share > 0.0 {
        let mut sp = np.clone();
        sp.extend([brake.threshold.to_bits(), brake.share.to_bits()]);
        let despecked = cx.gpu.buffer(3 * n);
        nrcj(cx, "nrcj_speck", n, &sp, &yuv, None, &despecked);
        yuv = despecked;
    }
    let blurred = gaussian(cx, &yuv, w, bh, 3, 0.8);
    let guide = cx.gpu.buffer(3 * n);
    nrcj(cx, "nrcj_pilot", n, &np, &yuv, Some(&blurred), &guide);
    drop(blurred);
    let mut filtered = cx.gpu.buffer(2 * n);
    nrcj(cx, "nrcj_uv", n, &[n as u32], &yuv, None, &filtered);
    drop(yuv);
    // dropped buffers only become reusable (and their memory free) once the GPU is done with them
    if sync_each {
        cx.sync();
    } else {
        cx.flush();
    }
    // paths (exp(−path), as on the CPU) and pair weights; the next scale's paths go to the scratch buffer,
    // free after the diffusion steps, as on the CPU
    let mut paths = cx.gpu.buffer(2 * n);
    nrcj(cx, "nrcj_links1", n, &np, &guide, None, &paths);
    let links = cx.gpu.buffer(2 * n);
    let mut lp = np.clone();
    lp.push(1);
    nrcj(cx, "nrcj_links", n, &lp, &guide, Some(&paths), &links);
    let mut scratch = cx.gpu.buffer(2 * n);
    for (k, &(delta, rate)) in plan.iter().enumerate() {
        let dp = [n as u32, w as u32, bh as u32, delta as u32, rate.to_bits()];
        for _ in 0..2 {
            nrcj(cx, "nrcj_dh", n, &dp, &filtered, Some(&links), &scratch);
            std::mem::swap(&mut filtered, &mut scratch);
            nrcj(cx, "nrcj_dv", n, &dp, &filtered, Some(&links), &scratch);
            std::mem::swap(&mut filtered, &mut scratch);
        }
        if let Some(&(next, _)) = plan.get(k + 1) {
            nrcj(cx, "nrcj_paths", n, &[n as u32, w as u32, bh as u32, delta as u32], &paths, None, &scratch);
            std::mem::swap(&mut paths, &mut scratch);
            let mut lp = np.clone();
            lp.push(next as u32);
            nrcj(cx, "nrcj_links", n, &lp, &guide, Some(&paths), &links);
        }
    }
    drop((scratch, paths, links, guide));
    if sync_each {
        cx.sync();
    } else {
        cx.flush();
    }
    filtered
}

/// The planes the per-pixel stage reads.
pub(crate) struct Prep {
    pub(crate) log_l: Arc<Buf>,
    pub(crate) base: Arc<Buf>,
    pub(crate) clarity: Option<Arc<Buf>>,
    pub(crate) texture: Option<Arc<Buf>>,
    /// Process V3: the sharpening band.
    pub(crate) sharpen: Option<Arc<Buf>>,
    pub(crate) dark: Option<Arc<Buf>>,
    /// Blurred chromaticity (local Moiré / Noise).
    pub(crate) chroma: Option<Arc<Buf>>,
    pub(crate) air: f32,
}

/// The spatial planes (`local::prepare`), reusing those in `planes`.
fn prepare(cx: &mut Cx<'_>, lin: &Buf, plan: &Plan<'_>, req: &RenderRequest, planes: &mut Planes) -> Prep {
    let (w, h) = (plan.w, plan.h);
    let n = w * h;
    let sig = local::plane_sigmas(&plan.settings, plan.px_per_long, plan.detail_scale, req.quality, plan.lr_tone);
    let log_l = match &planes.log_l {
        Some(b) => b.clone(),
        None => {
            let l = cx.gpu.buffer(n);
            map(cx, "log_lum_k", n, &[], [Some(lin), None, None], &l);
            let b = Arc::new(l);
            planes.log_l = Some(b.clone());
            b
        }
    };
    // a window on Apple ProRAW reads Highlights / Shadows' neighbourhood from the whole frame
    let whole = plan.frame_context.as_ref().zip(plan.frame.view).filter(|_| sig.base_gaussian);
    let base = match (sig.base.zip(sig.base_key(&plan.settings)), whole) {
        (Some((_, key)), Some((ctx, view))) => plane_at(&mut planes.base, key, || cx.gpu.upload(&local::context_window(ctx, view, w, h).data)),
        (Some((sg, key)), None) if sig.base_gaussian => plane_at(&mut planes.base, key, || gaussian(cx, &log_l, w, h, 1, sg)),
        (Some((sg, key)), None) => {
            plane_at(&mut planes.base, key, || tone_base(cx, &log_l, w, h, sg, sig.base_detail, local::base_keeps_gaps(&plan.settings)))
        }
        (None, _) => log_l.clone(),
    };
    let clarity = sig.clarity.map(|sg| plane_at(&mut planes.clarity, sg.to_bits(), || guided_fast(cx, &log_l, w, h, sg, local::CLARITY_EPS)));
    let texture = sig.texture.map(|sg| plane_at(&mut planes.texture, sg.to_bits(), || gaussian(cx, &log_l, w, h, 1, sg)));
    let sharpen = sig.sharpen.map(|sg| plane_at(&mut planes.sharpen, sg.to_bits(), || gaussian(cx, &log_l, w, h, 1, sg)));
    let (dark, air) = match sig.dark {
        None => (None, 1.0),
        Some(sg) => match &planes.dark {
            Some((k, d, air)) if *k == sg.to_bits() => (Some(d.clone()), *air),
            _ => {
                let d0 = cx.gpu.buffer(n);
                map(cx, "dark_k", n, &[], [Some(lin), None, None], &d0);
                let d = gaussian(cx, &d0, w, h, 1, sg);
                // airlight: a percentile of every 7th value, as on the CPU
                let m = n.div_ceil(local::AIRLIGHT_STEP);
                let sub = cx.gpu.buffer(m);
                map(cx, "subsample", m, &[local::AIRLIGHT_STEP as u32], [Some(&d), None, None], &sub);
                let air = local::airlight_of(cx.read(&sub, m));
                cx.flush();
                let b = Arc::new(d);
                planes.dark = Some((sg.to_bits(), b.clone(), air));
                (Some(b), air)
            }
        },
    };
    let chroma = sig.chroma.map(|sg| {
        plane_at(&mut planes.chroma, sg.to_bits(), || {
            let ch = cx.gpu.buffer(n * 3);
            map(cx, "chroma_k", n, &[], [Some(lin), None, None], &ch);
            gaussian(cx, &ch, w, h, 3, sg)
        })
    });
    Prep { log_l, base, clarity, texture, sharpen, dark, chroma, air }
}

/// The alpha an overlay shows of a mask that is not in the visible masks' buffer (a hidden one), on the CPU: the image
/// is read back only when the mask reads it.
fn cpu_overlay_mask(cx: &mut Cx<'_>, lin: &Buf, prep: &Prep, plan: &Plan<'_>, host: &mut Host, m: &lightcraft_develop::Mask) -> Plane {
    let (w, h) = (plan.w, plan.h);
    let ev = plan.settings.light.exposure as f32;
    let mattes = plan.mattes.as_deref();
    let by_depth = m.components.iter().any(|c| matches!(c.shape, lightcraft_develop::MaskShape::DepthRange { .. }));
    let free = if by_depth { None } else { cpu_masks::evaluate_one_without_guide(m, &plan.frame, w, h, ev, mattes) };
    free.unwrap_or_else(|| {
        let (img, l) = host.mask_guide(cx, lin, &prep.log_l, w, h);
        cpu_masks::evaluate_one_with_depth(m, &plan.frame, w, h, img, l, ev, mattes, plan.depth.as_ref().map(|d| d.field.as_ref()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every visible mask's alpha of the whole frame, one plane after the other.
    fn whole_masks(cx: &mut Cx<'_>, lin: &Buf, prep: &Prep, plan: &Plan<'_>, host: &mut Host) -> Option<Arc<Buf>> {
        let images = crate::masks::Images { lin, sampled: lin, prep };
        let target = crate::masks::cut::MaskTarget { cut: crate::masks::Cut::whole(plan.h), patches: &[], read_only: false };
        crate::masks::cut::masks_for_cut(cx, &images, plan, host, None, target).0
    }

    #[test]
    fn pressure_brush_alpha_matches_cpu() {
        use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape, Process};
        use lightcraft_geom::Point;
        use lightcraft_pipeline::masks::evaluate_one;

        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (64, 32);
        let img = Rgb32f::from_fn(w, h, |x, _| if x < 35 { [0.10, 0.12, 0.18] } else { [0.36, 0.31, 0.22] });
        let log_l = img.map(local::log_lum);
        let lin = gpu.upload(rgb_words(&img));
        let req = RenderRequest::fit(w, h);
        let paint = BrushStroke {
            points: vec![Point::new(0.125, 0.46875), Point::new(0.375, 0.46875), Point::new(0.875, 0.46875)].into(),
            pressure: vec![0.0, 1.0, 0.25].into(),
            size: 0.125,
            feather: 70.0,
            flow: 42.0,
            density: 75.0,
            ..Default::default()
        };
        let erase = BrushStroke {
            points: vec![Point::new(0.3125, 0.5625), Point::new(0.5625, 0.5625)].into(),
            pressure: vec![0.8, 0.2].into(),
            erase: true,
            ..paint.clone()
        };
        let mouse =
            BrushStroke { points: vec![Point::new(0.375, 0.6875), Point::new(0.75, 0.6875)].into(), pressure: Vec::new().into(), ..paint.clone() };
        let fixed = BrushStroke { pressure: vec![0.6; 3].into(), ..paint.clone() };
        for process in [Process::V14, Process::V15, Process::V16] {
            let s = DevelopSettings {
                process: process.version(),
                masks: [vec![paint.clone(), mouse.clone()], vec![paint.clone(), mouse.clone(), erase.clone()], vec![fixed.clone()]]
                    .into_iter()
                    .enumerate()
                    .map(|(id, strokes)| Mask {
                        id: id as u32,
                        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            let plan = lightcraft_pipeline::plan(&img, &SourceInfo::default(), &s, &req);
            let mut cx = Cx::new(gpu);
            let prep = prepare(&mut cx, &lin, &plan, &req, &mut Planes::default());
            let mut host = Host::default();
            let alpha = whole_masks(&mut cx, &lin, &prep, &plan, &mut host);
            assert!(host.lin.is_none() && host.log_l.is_none(), "{process:?} read back inputs for CPU mask evaluation");
            let got: Vec<f32> = cx.read(&alpha.expect("brush alpha buffer"), w * h * s.masks.len());
            let planes = got.chunks_exact(w * h);
            assert_eq!(planes.len(), s.masks.len());
            for (m, plane) in s.masks.iter().zip(planes) {
                let want = evaluate_one(m, &plan.frame, w, h, &img, &log_l, 0.0, None);
                for (i, (&g, &c)) in plane.iter().zip(&want.data).enumerate() {
                    assert!((g - c).abs() < 2e-4, "{process:?}, mask {}, pixel {i}: GPU {g}, CPU {c}", m.id);
                }
            }
            assert!(got[..w * h].iter().zip(&got[w * h..2 * w * h]).any(|(&painted, &erased)| painted - erased > 0.01));
        }
    }

    #[test]
    fn source_matte_masks_match_cpu_without_a_host_guide() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Rect;
        use lightcraft_pipeline::masks::{MatteKind, Mattes};
        use lightcraft_pipeline::visualize::{MaskView, Overlay};
        use lightcraft_raster::Image;

        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let src = Rgb32f::from_fn(64, 48, |x, _| if x < 28 { [0.10, 0.12, 0.18] } else { [0.36, 0.31, 0.22] });
        let mut mattes = Mattes::default();
        mattes.push(MatteKind::Sky, Image::from_fn(16, 12, |x, y| if 2 * y < x { 240 } else { 0 }));
        mattes.push(MatteKind::Skin, Image::from_fn(16, 12, |x, y| if x < 8 && y > 3 { 210 } else { 0 }));
        mattes.push(MatteKind::Hair, Image::from_fn(16, 12, |x, y| if x > 6 && y < 8 { 170 } else { 0 }));
        let info = SourceInfo { mattes: Some(Arc::new(mattes)), ..Default::default() };
        let people = |parts: &[&str]| MaskShape::people(0, parts.iter().map(ToString::to_string).collect());
        let cases = [
            ("sky", MaskShape::sky(), false, false, false),
            ("subject", MaskShape::subject(), false, false, false),
            ("background", MaskShape::background(), true, false, false),
            ("person parts", people(&["Face Skin", "Hair"]), false, true, false),
            ("missing part", people(&["Teeth"]), false, false, true),
        ];
        for (label, shape, invert_component, invert_mask, needs_guide) in cases {
            let refine = if matches!(shape, MaskShape::Sky { .. }) { 35.0 } else { 0.0 };
            let visible = Mask {
                id: 1,
                invert: invert_mask,
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: invert_component, shape }],
                ..Default::default()
            };
            let hidden = Mask { id: 2, visible: false, refine, ..visible.clone() };
            let mut s = DevelopSettings { orientation: Orientation::Rotate90, masks: vec![visible, hidden], ..Default::default() };
            s.crop.geometry.rect = Rect::new(0.08, 0.13, 0.86, 0.9);
            s.crop.geometry.angle = 4.0;
            s.geometry.horizontal = 12.0;
            let mut req = RenderRequest::fit(48, 64);
            req.overlay = Overlay::Mask { id: 2, view: MaskView::WhiteOnBlack, color: [0; 3], opacity: 100 };
            let plan = lightcraft_pipeline::plan(&src, &info, &s, &req);
            assert!(plan.frame.for_mask(true).mask_warp().is_some());
            let (w, h) = (plan.w, plan.h);
            let img = plan.frame.sample(&src, w, h);
            let log_l = img.map(local::log_lum);
            let lin = gpu.upload(rgb_words(&img));
            let mut cx = Cx::new(gpu);
            let prep = prepare(&mut cx, &lin, &plan, &req, &mut Planes::default());

            let mut host = Host::default();
            let alpha = whole_masks(&mut cx, &lin, &prep, &plan, &mut host);
            assert_eq!((host.lin.is_some(), host.log_l.is_some()), (needs_guide, needs_guide), "{label}, visible");
            let visible_alpha: Vec<f32> = cx.read(&alpha.expect("visible alpha buffer"), w * h);
            let mut host = Host::default();
            let hidden = req.overlay.mask(&plan.settings).expect("hidden overlay mask");
            let hidden_alpha = cpu_overlay_mask(&mut cx, &lin, &prep, &plan, &mut host, hidden);
            let needs_guide = needs_guide || refine > 0.0;
            assert_eq!((host.lin.is_some(), host.log_l.is_some()), (needs_guide, needs_guide), "{label}, overlay");
            for (m, got) in [(&plan.settings.masks[0], &visible_alpha), (hidden, &hidden_alpha.data)] {
                let want = cpu_masks::evaluate_one(m, &plan.frame, w, h, &img, &log_l, 0.0, info.mattes.as_deref());
                for (i, (&g, &c)) in got.iter().zip(&want.data).enumerate() {
                    assert!((g - c).abs() < 2e-4, "{label}, mask {}, pixel {i}: GPU {g}, CPU {c}", m.id);
                }
            }
        }
    }

    #[test]
    fn oversized_auxiliary_binding_skips_band_preparation() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = Arc::new(Rgb32f::from_fn(512, 343, |_, _| [0.2; 3]));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.grain.amount = 25.;
        let req = RenderRequest::fit(512, 343);
        let before = BAND_PREPARATIONS.get();
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        let result = crate::try_render(&src, &info, &s, &req, None);
        assert!(matches!(result, Err(crate::Fallback::Failed(ref why)) if why.contains("exceeds")), "{:?}", result.err());
        assert_eq!(BAND_PREPARATIONS.get(), before);
        s.grain.amount = 0.;
        crate::inject_fault(crate::Fault::Limit(1 << 20));
        assert!(crate::try_render(&src, &info, &s, &req, None).is_ok());
        assert_eq!(BAND_PREPARATIONS.get(), before + 1);
    }

    #[test]
    fn missing_final_storage_band_invalidates_the_whole_render() {
        if !crate::available() {
            lightcraft_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        // 1 MiB fits 170 RGB rows. Two complete bands precede the last three rows.
        let _limit = crate::ctx::LimitOverride::new(1 << 20);
        let src = Arc::new(Rgb32f::from_fn(512, 343, |_, _| [0.2; 3]));
        let info = SourceInfo::default();
        let s = DevelopSettings::default();
        let mut req = RenderRequest::fit(512, 343);
        for depth in [lightcraft_pipeline::OutputDepth::U8, lightcraft_pipeline::OutputDepth::F32Hdr] {
            req.depth = depth;
            crate::inject_fault(crate::Fault::DropWork);
            let result = crate::try_render(&src, &info, &s, &req, None);
            crate::reset_failures();
            assert!(
                matches!(result, Err(crate::Fallback::Failed(ref why)) if why.contains("1536 of 1536 pixels unwritten in rows 340..343 of the 512×343 image")),
                "{:?}",
                result.err()
            );
            assert!(crate::try_render(&src, &info, &s, &req, None).is_ok());
        }
    }

    // Comparing whole renders alone would also pass if every edit fell back to the CPU.
    #[test]
    fn lens_blur_keeps_rgb_on_device_and_replays_unsupported_masks_from_the_original() {
        use lightcraft_develop::{FocusShape, Mask, MaskComponent, MaskOp, MaskShape};
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            lightcraft_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let mut cx = Cx::new(gpu);
        // At this width the coarsest cells need the cooperative gather kernel.
        let (w, h) = (2061, 91);
        let src = Rgb32f::from_fn(w, h, |x, y| if (x + y) % 2 == 0 { [0.8; 3] } else { [0.1; 3] });
        let mut s = DevelopSettings::default();
        s.lens_blur.enabled = true;
        s.lens_blur.shape = FocusShape::Round;
        s.lens_blur.amount = 100.0;
        let run = |cx: &mut Cx<'_>, s: &DevelopSettings| {
            let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), s, &RenderRequest::fit(w, h));
            device_lens_blur(cx, gpu.upload(rgb_words(&src)), &plan)
        };
        let blurred = run(&mut cx, &s).ok().expect("fixed focus runs on the GPU");
        let actual = cx.read_rgb(&blurred, w, h);
        let mut expected = src.clone();
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        lightcraft_pipeline::lens_blur::apply(&mut expected, &s, &plan.frame, plan.px_per_long, None);
        assert_ne!(expected.data, src.data);
        assert_eq!(actual.data.len(), expected.data.len());
        for (a, b) in rgb_words(&actual).iter().zip(rgb_words(&expected)) {
            assert!((a - b).abs() < 1e-4, "linear RGB mismatch: {a} vs {b}");
        }

        // At a small radius RGB fits this limit, but the four-channel cell sums do not.
        s.lens_blur.amount = 5.0;
        {
            let _limit = crate::ctx::LimitOverride::new((w * h * 12) as u64);
            let original = run(&mut cx, &s).err().expect("the grid exceeds the device limit");
            assert!(!crate::ctx::failed(), "preflight should leave the device usable");
            assert_eq!(cx.read_rgb(&original, w, h).data, src.data);
        }

        let shape = MaskShape::LuminanceRange { lo: 0.2, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 };
        let mut mask = Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Mask::default() };
        mask.adjust.lens_blur = 50.0;
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        assert!(!lightcraft_pipeline::lens_blur::needs_image(&plan), "a fixed focus needs no image");
        s.masks.push(mask);
        let plan = lightcraft_pipeline::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
        assert!(lightcraft_pipeline::lens_blur::needs_image(&plan), "a luminance range needs the image before any pass runs");
        let original = run(&mut cx, &s).err().expect("the range mask needs the blurred RGB");
        assert_eq!(cx.read_rgb(&original, w, h).data, src.data);
    }

    #[test]
    fn display_rejects_an_unwritten_pixel_outside_the_histogram_grid() {
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return lightcraft_testkit::skip!(Gpu, "no GPU adapter") };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (1001, 1001);
        let mut pixels = vec![u32::from_le_bytes([32, 64, 128, 255]); w * h];
        // A frame over one megapixel is sampled every other row and column, skipping (1, 1).
        pixels[w + 1] = 0;
        let out = gpu.upload(&pixels);
        assert!(to_texture(&mut Cx::new(gpu), &out, (w, h), None, None, None).is_none());
        assert_eq!(crate::ctx::take_failure().map(|f| f.kind), Some(FailKind::Incomplete));
    }

    /// Two exports side by side: each band plan leaves room for the other render, so the two together
    /// stay within the free memory they both measured.
    #[test]
    fn band_budget_leaves_room_for_every_render_on_the_device() {
        let (free, pooled) = (3000u64 << 20, 200u64 << 20);
        let alone = band_budget_from(free, pooled, 1);
        assert_eq!(alone, (3200usize << 20) - VRAM_RESERVE as usize);
        assert_eq!(band_budget_from(free, pooled, 0), alone, "the render itself is always counted");
        let two = band_budget_from(free, pooled, 2);
        assert_eq!(two, alone - VRAM_RESERVE as usize);
        assert_eq!(band_budget_from(100 << 20, 0, 3), 0, "nothing left: no band fits, the CPU runs the step");
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = AtomicUsize::new(0);
        {
            let _a = InFlight::new(&count);
            let _b = InFlight::new(&count);
            assert_eq!(count.load(Ordering::Relaxed), 2);
        }
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn coverage_mask_matches_per_pixel_decision() {
        use lightcraft_develop::{EmbeddedLens, EmbeddedWarp};
        let lens = EmbeddedLens {
            warp: Some(EmbeddedWarp {
                planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002]; 3],
                center: lightcraft_geom::Point::new(0.52, 0.48),
                radius: 0.6,
            }),
            vignette: None,
            stages: Default::default(),
            source: Default::default(),
        };
        let mut s = DevelopSettings::default();
        s.optics.lens_profile = true;
        s.optics.distortion = -40.0;
        s.geometry.horizontal = -15.0;
        s.geometry.rotate = 3.0;
        for orientation in [Orientation::Normal, Orientation::Rotate270] {
            s.orientation = orientation;
            let f = lightcraft_pipeline::geometry::Frame::with_lens(900, 600, &s, true, Some(&lens));
            let wp = f.warp.as_ref().expect("warp");
            // widths that do and don't fill the last word; heights that do and don't fill the last band
            for (w, h) in [f.fit(700, 700), (333, 221), (64, 16), (1, 1)] {
                let o2t = f.out_to_oriented(w, h);
                let mask = coverage_mask(wp, &o2t, (w, h), [0, 0]);
                let words = w.div_ceil(32);
                assert_eq!(mask.len(), words * h);
                for y in 0..h {
                    for x in 0..w {
                        let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
                        assert_eq!(bit, wp.covers(&o2t, x, y), "{orientation:?} {w}x{h}: pixel {x},{y}");
                    }
                    let pad = mask[y * words + words - 1] >> (w % 32);
                    assert!(w.is_multiple_of(32) || pad == 0, "padding bits set");
                }
            }
        }
    }

    /// The perspective horizon in view: its denominator is exactly 0 on output row 75 (clamped to 1e-300) and
    /// changes sign there, so the blocks around it are undecided (clamp, and division by a range that may hold
    /// zero) and are decided per pixel, while blocks clear of it are filled at once.
    #[test]
    fn coverage_mask_with_the_horizon_in_view() {
        use lightcraft_geom::{Affine, Homography};
        let (w, h) = (900, 600);
        let mut wp = lightcraft_pipeline::optics::Warp::identity(w as f64, h as f64);
        // centred coordinates: v = (y − 300) / 450, denominator 2·v + m8, exactly 0 at y = 75.5
        let m8 = -((75.5 - 300.0) / 450.0 * 2.0);
        wp.persp_inv = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, m8]);
        wp.persp = wp.persp_inv.inverse().expect("invertible");
        let o2t = Affine::IDENTITY;
        assert_eq!(wp.block_coverage(&o2t, 0, 32, 64, 80), None, "the block holding the horizon");
        assert_eq!(wp.block_coverage(&o2t, 0, 32, 0, 16), Some(false), "beyond the horizon");
        assert_eq!(wp.block_coverage(&o2t, 448, 480, 288, 304), Some(true), "the centre");
        let mask = coverage_mask(&wp, &o2t, (w, h), [0, 0]);
        let words = w.div_ceil(32);
        let mut covered = 0;
        for y in 0..h {
            for x in 0..w {
                let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
                assert_eq!(bit, wp.covers(&o2t, x, y), "pixel {x},{y}");
                covered += bit as usize;
            }
        }
        assert!(covered > 0 && covered < w * h, "{covered} px covered");
    }

    /// The blur against `lightcraft_raster::blur::gaussian`: widths that do and don't fill the last
    /// workgroup, windows wider than the image, 1, 2 (as two planes) and 3 channels, and wide
    /// radii on tall and wide sizes.
    #[test]
    fn gaussian_matches_cpu() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lightcraft_raster::blur;
        let Some(gpu) = crate::device() else { return };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let v = |x: usize, y: usize, c: usize| ((x * 7 + y * 13 + c * 5) % 17) as f32 / 16.0 + if x % 61 < 3 { 2.0 } else { 0.0 };
        for (w, h) in [(1000, 5), (257, 3), (5, 4), (1, 9), (300, 70), (70, 300)] {
            for sigma in [0.8f32, 2.0, 4.5, 30.0, 250.0, 1000.0] {
                let planes: Vec<Plane> = (0..3).map(|c| Plane::from_fn(w, h, |x, y| v(x, y, c))).collect();
                let want: Vec<Plane> = planes.iter().map(|p| blur::gaussian(p, sigma)).collect();
                for nc in [1, 2, 3] {
                    let words: Vec<f32> = (0..w * h).flat_map(|i| (0..nc).map(move |c| (i, c))).map(|(i, c)| planes[c].data[i]).collect();
                    let mut cx = Cx::new(gpu);
                    let src = gpu.upload(&words);
                    let out = gaussian(&mut cx, &src, w, h, nc, sigma);
                    let got: Vec<f32> = cx.read(&out, w * h * nc);
                    for (i, g) in got.iter().enumerate() {
                        let want = want[i % nc].data[i / nc];
                        assert!((g - want).abs() < 1e-5 * (1.0 + sigma / 10.0), "{w}×{h} nc={nc} sigma={sigma}: word {i} {g} vs {want}");
                    }
                }
            }
        }
    }

    /// Kernel timings on a 24 MP plane: `cargo test --release -p lightcraft-gpu -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_kernels() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (6000, 4000);
        eprintln!("{} ({:?})", gpu.info.name, gpu.info.backend);
        let src = gpu.upload(&vec![0.5f32; w * h * 3]);
        let time = |name: &str, f: &mut dyn FnMut(&mut Cx<'_>)| {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let mut cx = Cx::new(gpu);
                cx.sync();
                let t = std::time::Instant::now();
                f(&mut cx);
                cx.sync();
                best = best.min(t.elapsed().as_secs_f64() * 1e3);
            }
            // a failed render records no more work (and the failure sticks to this thread): a
            // timing after one would measure nothing
            match crate::ctx::take_failure() {
                Some(f) => eprintln!("{name:<40} failed: {}", f.reason),
                None => eprintln!("{name:<40} {best:.1} ms"),
            }
        };
        for nc in [1, 2, 3] {
            let out = gpu.buffer(w * h * nc);
            // noise reduction's radii, Texture's and Dehaze's at 6000 px
            for r in [2, 8, 16, 32, 64, 120, 500, 2000] {
                for (k, horizontal) in [("box_h", true), ("box_v", false)] {
                    time(&format!("{k} nc={nc} r={r}"), &mut |cx| box_pass(cx, (horizontal, r), &src, &out, (w, h), nc, 0));
                }
            }
        }
        // sigma 120 is Dehaze at 6000 px
        for nc in [1, 3] {
            for sigma in [2.0f32, 8.0, 16.0, 32.0, 120.0, 500.0] {
                time(&format!("gaussian nc={nc} sigma={sigma}"), &mut |cx| drop(gaussian(cx, &src, w, h, nc, sigma)));
            }
        }
        time("gaussian nc=2 sigma=2", &mut |cx| drop(gaussian(cx, &src, w, h, 2, 2.0)));
        time("gaussian nc=3 sigma=4.5 (colour NR)", &mut |cx| drop(gaussian(cx, &src, w, h, 3, 4.5)));
        time("map log_lum", &mut |cx| {
            let o = cx.gpu.buffer(w * h);
            map(cx, "log_lum_k", w * h, &[], [Some(&src), None, None], &o);
        });
        time("guided sigma=1.75", &mut |cx| drop(guided(cx, &src, w, h, 1.75, 0.01)));
    }

    /// The tiled median kernels select exactly what the CPU's sorted window does: edge tiles,
    /// planes smaller than a tile or a window, every radius and many ties.
    #[test]
    fn median_matches_cpu_bit_for_bit() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else { return lightcraft_testkit::skip!(Gpu, "no GPU adapter") };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for (w, h) in [(1, 1), (2, 3), (5, 70), (70, 5), (63, 65), (130, 67), (200, 129)] {
            // a coarse level set gives ties; a smooth ramp and fine noise give distinct values
            let mut p = Plane::new(w, h);
            for (i, o) in p.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                *o = match (next() % 3, next()) {
                    (0, v) => (v % 7) as f32 * 0.5 - 2.0,
                    (1, v) => (x + 2 * y) as f32 * 0.01 + (v % 100) as f32 * 1e-4,
                    (_, v) => (v % 10_000) as f32 * 1e-3 - 5.0,
                };
            }
            let src = gpu.upload(&p.data);
            for r in 1..=local::BASE_DETAIL_MAX {
                let mut cx = Cx::new(gpu);
                let out = median_hv(&mut cx, &src, w, h, r);
                let got: Vec<f32> = cx.read(&out, w * h);
                let want = local::median_hv(&p, r);
                let bad = got.iter().zip(&want.data).position(|(g, c)| g.to_bits() != c.to_bits());
                assert!(bad.is_none(), "{w}×{h} r={r}: pixel {bad:?}");
            }
        }
    }

    /// Highlights/shadows base timings on the #3460 frame size:
    /// `cargo test --release -p lightcraft-gpu bench_tone_base -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_tone_base() {
        let Some(gpu) = crate::device() else { return eprintln!("no gpu: {:?}", crate::unavailable_reason()) };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let (w, h) = (6960, 4640);
        let r = local::base_detail_radius(w as f64);
        eprintln!("{} ({:?}) r={r}", gpu.info.name, gpu.info.backend);
        let l: Vec<f32> = (0..w * h).map(|i: usize| ((i.wrapping_mul(2_654_435_761)) % 1000) as f32 / 250.0 - 6.0).collect();
        let src = gpu.upload(&l);
        let time = |name: &str, f: &mut dyn FnMut(&mut Cx<'_>)| {
            let mut ts = Vec::new();
            for _ in 0..9 {
                let mut cx = Cx::new(gpu);
                cx.sync();
                let t = std::time::Instant::now();
                f(&mut cx);
                cx.sync();
                ts.push(t.elapsed().as_secs_f64() * 1e3);
            }
            ts.sort_by(f64::total_cmp);
            eprintln!("{name:<40} min {:.1} ms  median {:.1} ms", ts[0], ts[4]);
        };
        let sigma = 0.015 * w as f32;
        time("median_hv", &mut |cx| drop(median_hv(cx, &src, w, h, r)));
        time("detail_free", &mut |cx| drop(detail_free(cx, &src, w, h, r)));
        time("guided_fast", &mut |cx| drop(guided_fast(cx, &src, w, h, sigma, local::BASE_EPS)));
        time("tone_base", &mut |cx| drop(tone_base(cx, &src, w, h, sigma, r, true)));
    }

    /// The device scores Remove's candidate sources like the CPU and picks the same one.
    #[test]
    fn auto_source_picks_the_cpu_candidate() {
        // (creating the device writes the crash sentinel another test swaps out)
        let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(gpu) = crate::device() else {
            let why = crate::unavailable_reason().unwrap_or_default();
            assert!(!why.contains("kernels failed to build"), "{why}");
            return;
        };
        let _scope = crate::ctx::RenderScope::new(gpu);
        let img = lightcraft_scenes::demo_library()[3].render(640, 427);
        let buf = gpu.upload(rgb_words(&img));
        let mut differ = Vec::new();
        for (tx, ty, r) in [(25.6, 213.0, 19.2), (320.0, 192.0, 19.2), (100.0, 50.0, 12.0), (600.0, 400.0, 25.0), (320.0, 213.0, 6.0)] {
            let mut cx = Cx::new(gpu);
            let g = auto_source(&mut cx, &buf, img.width, img.height, (tx, ty), r);
            let c = lightcraft_pipeline::spots::auto_source(&img, (tx, ty), r);
            if g != c {
                differ.push(((tx, ty, r), g, c));
            }
        }
        assert!(differ.is_empty(), "(target, gpu, cpu): {differ:?}");
    }

    #[test]
    fn orient_map_matches_image_oriented() {
        use Orientation::*;
        let img = Rgb32f::from_fn(5, 3, |x, y| [x as f32, y as f32, 0.0]);
        for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
            let r = img.oriented(o);
            let m = orient_map(o, 5, 3);
            for y in 0..r.height {
                for x in 0..r.width {
                    let (x, y) = (x as i32, y as i32);
                    let (sx, sy) = (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                    assert_eq!(r.get(x as usize, y as usize), img.get(sx as usize, sy as usize), "{o:?} at {x},{y}");
                }
            }
        }
    }
}
