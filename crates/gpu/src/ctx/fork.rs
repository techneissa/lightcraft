//! The fork's own device code, kept out of official's `ctx.rs`.

use super::{Buf, FailKind, Gpu, Tracked, fail, failed};
use std::sync::atomic::AtomicU64;

#[cfg(test)]
thread_local! {
    /// Bytes of the live buffers this thread made (with the pool's or a new allocation's own size), and the most at once
    /// since [`thread_bytes`] last started it over (tests: what one render holds, whatever other tests do meanwhile).
    pub(super) static THREAD_BYTES: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// The most bytes of buffers this thread's live buffers held at once since the last call (tests); starts over from now.
#[cfg(test)]
pub(crate) fn thread_bytes() -> u64 {
    THREAD_BYTES.with(|c| {
        let (now, peak) = c.get();
        c.set((now, now));
        peak
    })
}

/// Most bytes allocated at once since launch ([`GpuMemory::peak`]).
pub(super) static HIGH: AtomicU64 = AtomicU64::new(0);

/// Bytes of one noise-reduction band where the device's free memory is unknown (see
/// [`crate::set_band_budget`]).
pub(crate) static BAND_BUDGET: AtomicU64 = AtomicU64::new(DEFAULT_BAND_BYTES);

/// Default for [`BAND_BUDGET`] (apps derive it from their memory budget).
pub(crate) const DEFAULT_BAND_BYTES: u64 = 384 << 20;

thread_local! {
    /// (readbacks, bytes asked for) by this thread's renders so far.
    pub(super) static READBACKS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// Readbacks (device buffer to host memory) this thread's renders have made, and the bytes they asked for: a test counts what a
/// render reads back (a mask evaluated on the CPU reads the whole image).
pub fn readbacks() -> (u64, u64) {
    READBACKS.with(std::cell::Cell::get)
}

impl Buf {
    /// A live buffer of `len` values (in tests also counted in [`thread_bytes`]).
    pub(super) fn held(buf: Tracked, len: usize) -> Buf {
        #[cfg(test)]
        THREAD_BYTES.with(|c| {
            let now = c.get().0 + buf.0.size();
            c.set((now, c.get().1.max(now)));
        });
        Buf { buf: Some(buf), len }
    }
}

impl Gpu {
    /// Upload the sub-rectangle `[x0, y0, x1, y1)` of `src` as packed RGB f32s, copying rows
    /// in parallel straight into the queue's staging buffer (no intermediate host copy) and
    /// reusing a pooled device buffer when available.
    pub fn upload_rgb_rect(&self, src: &lightcraft_raster::Rgb32f, rect: [usize; 4]) -> Buf {
        let [x0, y0, x1, y1] = rect;
        if x0 == 0 && y0 == 0 && x1 == src.width && y1 == src.height {
            return self.upload(&src.data);
        }
        let rw = x1.saturating_sub(x0).min(src.width.saturating_sub(x0));
        let rh = y1.saturating_sub(y0).min(src.height.saturating_sub(y0));
        let len = rw.saturating_mul(rh).saturating_mul(3);
        let byte_len = len.saturating_mul(4);
        if failed() {
            return Buf::held(Tracked::new(self.placeholder()), len);
        }
        if byte_len == 0 {
            return self.buffer(1);
        }
        if byte_len as u64 > self.limit() {
            self.over_limit(byte_len as u64);
            return Buf::held(Tracked::new(self.placeholder()), len);
        }
        let Some(size) = wgpu::BufferSize::new(byte_len as u64) else {
            return self.buffer(1);
        };
        let buf = self.buffer(len);
        if let Some(mut view) = self.queue.write_buffer_with(buf.raw(), 0, size) {
            const PART: usize = 1 << 20;
            let row_bytes = rw * 12;
            let copy_span = |mut dst: wgpu::WriteOnly<'_, [u8]>, mut out_off: usize| {
                let mut dst_pos = 0;
                let total = dst.len();
                while dst_pos < total {
                    let dy = out_off / row_bytes;
                    let in_row = out_off % row_bytes;
                    let take = (row_bytes - in_row).min(total - dst_pos);
                    let row_start = (y0 + dy) * src.width + x0;
                    if let Some(row) = src.data.get(row_start..row_start + rw) {
                        let row_slice: &[u8] = bytemuck::cast_slice(row);
                        dst.slice(dst_pos..dst_pos + take).copy_from_slice(&row_slice[in_row..in_row + take]);
                    }
                    dst_pos += take;
                    out_off += take;
                }
            };
            {
                let (whole, tail) = view.slice(..).into_chunks::<PART>();
                let tail_off = whole.len() * PART;
                let mut parts: Vec<_> = whole.into_iter().enumerate().map(|(i, d)| Some((i * PART, d))).collect();
                lightcraft_raster::par_rows(&mut parts, 1, |_, part| {
                    for (off, d) in part.iter_mut().filter_map(Option::take) {
                        copy_span(wgpu::WriteOnly::<[u8]>::from(d), off);
                    }
                });
                copy_span(tail, tail_off);
            }
            drop(view);
        } else {
            fail(FailKind::OutOfMemory, "out of device memory: the upload's staging buffer couldn't be allocated".into());
        }
        buf
    }
}

/// The shader constants of the shared colour matcher, Recolor and Keep Color.
pub(super) fn color_match_constants() -> String {
    use lightcraft_pipeline::color_match::{FROM_COLOURED, MATCH_WORDS, PIXEL_COLOURED, VIEW_DIM, VIEW_GLOW, WEAK_CHROMA};
    use lightcraft_pipeline::color_swap::SWAP_WORDS;
    use lightcraft_pipeline::keep_color::BOOST_SCALE;
    let mut s = String::new();
    s += &format!(
        "const MATCH_WORDS: u32 = {MATCH_WORDS}u;\nconst SWAP_WORDS: u32 = {SWAP_WORDS}u;\nconst KC_BOOST_SCALE: f32 = {BOOST_SCALE:?};\nconst CM_DIM: f32 = {VIEW_DIM:?};\nconst CM_GLOW: f32 = {VIEW_GLOW:?};\n"
    );
    s += &format!("const CM_FROM0: f32 = {:?};\nconst CM_FROM1: f32 = {:?};\n", FROM_COLOURED[0], FROM_COLOURED[1]);
    s += &format!("const CM_PIX0: f32 = {:?};\nconst CM_PIX1: f32 = {:?};\n", PIXEL_COLOURED[0], PIXEL_COLOURED[1]);
    let [w0, w1, w2, w3] = WEAK_CHROMA;
    s += &format!("const CM_WEAK0: f32 = {w0:?};\nconst CM_WEAK1: f32 = {w1:?};\nconst CM_WEAK2: f32 = {w2:?};\nconst CM_WEAK3: f32 = {w3:?};\n");
    s
}

/// The shader constants of the masks' Recolor and grading.
pub(super) fn recolor_constants() -> String {
    use lightcraft_pipeline::recolor::{
        DARK_FADE, GREY_CHROMA, HUE_ONLY_CHROMA, LIGHT_FADE, MAX_CHROMA_RATIO, MAX_HUE_OFFSET, MIN_CHROMA, MIN_REF_L,
    };
    let r = lightcraft_pipeline::finish::MASK_RECOLOR;
    let g = lightcraft_pipeline::finish::MASK_GRADING;
    let mut s = String::new();
    s += &format!(
        "const MASK_RECOLOR: u32 = {r}u;\nconst MASK_GRADING: u32 = {g}u;\nconst RC_GREY0: f32 = {:?};\nconst RC_GREY1: f32 = {:?};\n",
        GREY_CHROMA[0], GREY_CHROMA[1]
    );
    s += &format!("const RC_MIN_C0: f32 = {:?};\nconst RC_MIN_C1: f32 = {:?};\n", MIN_CHROMA[0], MIN_CHROMA[1]);
    let [h0, h1, h2, h3] = HUE_ONLY_CHROMA;
    s += &format!("const RC_HUE_C0: f32 = {h0:?};\nconst RC_HUE_C1: f32 = {h1:?};\nconst RC_HUE_C2: f32 = {h2:?};\nconst RC_HUE_C3: f32 = {h3:?};\n");
    s += &format!("const RC_DARK0: f32 = {:?};\nconst RC_DARK1: f32 = {:?};\n", DARK_FADE[0], DARK_FADE[1]);
    s += &format!("const RC_LIGHT0: f32 = {:?};\nconst RC_LIGHT1: f32 = {:?};\n", LIGHT_FADE[0], LIGHT_FADE[1]);
    s += &format!(
        "const RC_MAX_CHROMA: f32 = {MAX_CHROMA_RATIO:?};\nconst RC_MAX_HUE: f32 = {MAX_HUE_OFFSET:?};\nconst RC_MIN_L: f32 = {MIN_REF_L:?};\n"
    );
    s
}

/// The shader constants of a decontaminated edge (`fork/perf-decontam-gpu.md`).
pub(super) fn decontam_constants() -> String {
    let (e0, e1) = lightcraft_pipeline::decontam::EDGE;
    let mut s = String::new();
    s += &format!(
        "const DC_E0: f32 = {e0:?};\nconst DC_E1: f32 = {e1:?};\nconst DC_PX: u32 = {}u;\nconst DC_DESC: u32 = {}u;\n",
        lightcraft_pipeline::decontam::PX_WORDS,
        crate::decontam::DESC_WORDS
    );
    s
}
