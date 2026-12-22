use std::path::Path;

use super::preview::{fit_box, fs_preview_loader, preview_orientation};
use super::probe::probe_bytes;
use super::{Arc, DenoiseSpec, FileLoader, FileProbe, Filter, LoadOptions, PairLoader, ReducedLoader, fit};
use crate::media::RawDecode;

/// The file's first [`lightcraft_raw::PREVIEW_PREFIX`] bytes (or the whole file when it is shorter),
/// which is what every format [`lightcraft_raw::bounded_preview`] covers keeps its pointer in.
pub(super) fn read_prefix(file: &mut std::fs::File, path: &str, total: u64) -> Result<Vec<u8>, String> {
    let len = lightcraft_raw::PREVIEW_PREFIX.min(usize::try_from(total).unwrap_or(usize::MAX));
    read_prefix_at(file, path, len as u64)
}

/// The file's first `len` bytes, read from the start.
pub(super) fn read_prefix_at(file: &mut std::fs::File, path: &str, len: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let len = usize::try_from(len).map_err(|_| format!("{path}: file too large"))?;
    let mut prefix = vec![0u8; len];
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    file.read_exact(&mut prefix).map_err(|e| format!("{path}: {e}"))?;
    Ok(prefix)
}

/// The end of a Fuji RAF's preview block, from the two big-endian u32s every RAF header carries at
/// 84 (offset) and 88 (length) — the same fields `lightcraft_raw`'s RAF reader uses, read here
/// without the rest of the file so the prefix can be made big enough first.
pub(super) fn raf_preview_extent(prefix: &[u8]) -> Option<u64> {
    if !prefix.starts_with(b"FUJIFILMCCD-RAW") {
        return None;
    }
    let u32_at = |at: usize| prefix.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).map(u64::from);
    let (offset, len) = (u32_at(84)?, u32_at(88)?);
    (offset > 0 && len > 0).then(|| offset.checked_add(len)).flatten()
}

/// The display-ready preview of a raw whose embedded JPEG was already located: the counterpart of
/// [`embedded_preview_srgb`] for [`preview_window`], which does not re-read the container.
/// `adobe_rgb`: the container declares the preview Adobe RGB ([`PreviewRead::adobe_rgb`]), applied
/// as [`decode_raw_preview`] applies it. `None` when the bytes are not a decodable image.
pub(super) fn quick_image_srgb(header: &[u8], window: &[u8], adobe_rgb: bool, max_edge: usize) -> Option<lightcraft_raster::Rgba8> {
    // a plain sRGB camera JPEG (nearly all of them) straight to 8-bit (PERF-CULL-3: 45 MP preview
    // of an EOS R5 C fitted to 2560 px, 194 → ~110 ms); anything else takes the general decode
    let edge = u32::try_from(max_edge).unwrap_or(u32::MAX);
    if !adobe_rgb && let Ok(Some((image, orientation))) = lightcraft_codecs::decode_jpeg_srgb8_fit(window, edge, edge) {
        return Some(image.oriented(preview_orientation(header, orientation)));
    }
    let decoded = if adobe_rgb && window.starts_with(&[0xff, 0xd8]) {
        lightcraft_codecs::decode_jpeg_with_fallback(window, fit_box(max_edge), lightcraft_codecs::NamedSpace::AdobeRgb)
    } else {
        lightcraft_codecs::decode(window, fit_box(max_edge))
    };
    let mut d = decoded.ok()?;
    if d.image.width.max(d.image.height) > max_edge {
        d.image = fit(&d.image, max_edge, max_edge, Filter::Box);
        d.alpha = None;
    }
    // The JPEG's own EXIF orientation, else the raw's (from its header), as the whole-file path does
    Some(d.to_srgb8().oriented(preview_orientation(header, d.orientation)))
}

/// The filesystem-backed [`PairLoader`]: the file is read and decoded once, and developed as usual and from the photo's
/// denoised picture. It holds two pictures at once, so it counts for more at the memory gate than a plain load.
pub fn fs_pair_loader() -> PairLoader {
    Arc::new(|path: &str, max_edge: usize, spec: &DenoiseSpec, options: LoadOptions, with: RawDecode<'_>| {
        let len = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
        let weight = len.saturating_mul(if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 4 } else { 10 });
        let gate = crate::memory::work_gate();
        let permit = if crate::memory::is_background() { gate.acquire(weight) } else { gate.acquire_urgent(weight) };
        let bytes = crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
        // (macOS's picture for the transfer is drawn before LightCraft develops both: the larger of the two weighs)
        let Some(_permit) = macos_permit(gate, permit, weight, &bytes, super::macos::TRANSFER_EDGE, options) else {
            return Err(crate::media::STOPPED.to_string());
        };
        let r =
            super::load::load_file(Path::new(path), bytes, max_edge, Some(spec), false, options, with).map(|(img, twin, info, _)| (img, twin, info));
        crate::memory::release();
        r
    })
}

/// Filesystem-backed hooks (native). On the web the host installs bytes-based hooks instead.
///
/// Their working memory is bounded by [`crate::memory::work_gate`]: background loads (grid
/// thumbnails, neighbour prefetch: [`crate::memory::in_background`]) and import probes wait while
/// too much is in flight, each counting its file's size times the expansion of decoding it;
/// interactive loads (the loupe, exports) never wait — they are counted, so background work
/// yields to them.
pub fn fs_hooks() -> (FileLoader, FileProbe) {
    let loader: FileLoader = Arc::new(|path: &str, max_edge: usize, options: LoadOptions, with: RawDecode<'_>| {
        fs_load(path, max_edge, options, |bytes| {
            super::load::load_file(Path::new(path), bytes, max_edge, None, false, options, with).map(|(img, _, info, _)| (img, info))
        })
    });
    let probe: FileProbe = Arc::new(|path: &str| {
        // one open, then everything from the open file: its size and modification time are not
        // round trips of their own (on a network share each of them is one)
        let file = crate::read_file::open_for_read(path).map_err(|e| format!("{path}: {e}"))?;
        let meta = file.metadata().ok();
        let len = meta.as_ref().map_or(0, |m| usize::try_from(m.len()).unwrap_or(usize::MAX));
        let _permit = crate::memory::work_gate().acquire(len);
        let bytes = crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
        let mut info = probe_bytes(path, &bytes)?;
        info.file_modified = meta.as_ref().and_then(modified_iso);
        Ok(info)
    });
    (loader, probe)
}

/// The filesystem [`ReducedLoader`]: [`super::load::load_vec_reduced`] of the file, gated like [`fs_hooks`]' loader.
pub fn fs_reduced_loader() -> ReducedLoader {
    Arc::new(|path: &str, max_edge: usize, options: LoadOptions, with: RawDecode<'_>| {
        fs_load(path, max_edge, options, |bytes| {
            super::load::load_file(Path::new(path), bytes, max_edge, None, true, options, with).map(|(img, _, info, reduced)| (img, info, reduced))
        })
    })
}

/// Read `path` and `load` it, waiting on [`crate::memory::work_gate`] as [`fs_hooks`] explains.
fn fs_load<T>(path: &str, max_edge: usize, options: LoadOptions, load: impl FnOnce(Vec<u8>) -> Result<T, String>) -> Result<T, String> {
    let len = std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0);
    let weight = len.saturating_mul(if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 3 } else { 6 });
    let gate = crate::memory::work_gate();
    let Some(permit) = gate.acquire_for_current(weight, crate::memory::is_stopped) else {
        return Err(crate::media::STOPPED.to_string());
    };
    let bytes = crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
    let Some(_permit) = macos_permit(gate, permit, weight, &bytes, max_edge, options) else {
        return Err(crate::media::STOPPED.to_string());
    };
    crate::media::shared_decode::mark_decoding();
    let r = load(bytes);
    // the file, the samples and the intermediate images are gone: give their pages back
    crate::memory::release();
    r
}

/// The memory gate weight of a load that would weigh `own` without macOS Colour, once its `bytes` are read: a photo on
/// macOS Colour (on a Mac that can render it) weighs Core Image's peak footprint for a picture no larger than
/// `macos_edge` (`files::macos::gate_weight`: 1 GB at any size up to 33 MP, more for larger sensors), far more than
/// its file size times the decode's expansion; `None` for any other load. If the decoder then fails, the Camera
/// Matching decode that replaces it fits in the same weight.
///
/// A picture no larger than a preview ([`SMALL_MACOS_EDGE`]: grid thumbnails, the loupe's preview) weighs at most half
/// of the gate's `gate_limit`, so two of them run side by side (the decoder runs at most two that small,
/// `lightcraft_macraw`'s slots) instead of one at a time: one at a time, a folder's thumbnails came in one every 0.4 s
/// (issue #352). A larger one keeps its whole weight: it waits until the gate is empty, and nothing starts beside it.
pub(crate) fn load_weight(
    own: usize,
    bytes: &[u8],
    macos_edge: usize,
    options: LoadOptions,
    macos_available: bool,
    gate_limit: usize,
) -> Option<usize> {
    let macos = options.colour == lightcraft_develop::CameraColour::Macos && macos_available;
    macos.then(|| {
        let weight = own.max(super::macos::gate_weight(bytes, macos_edge));
        if macos_edge <= SMALL_MACOS_EDGE { weight.min((gate_limit / 2).max(1)) } else { weight }
    })
}

/// The largest macOS Colour picture that counts as small at the memory gate ([`load_weight`]): a preview's edge, as the
/// decoder's own slots count it.
pub(crate) const SMALL_MACOS_EDGE: usize = crate::media::SourceLevel::Preview.max_edge();

/// The permit a load holds while it decodes: `permit` (its own weight, taken before the file was read), or for a
/// macOS Colour load ([`load_weight`]) Core Image's weight instead, waited for even by an interactive load, so a
/// full-size render never has another beside it.
pub(super) fn macos_permit<'g>(
    gate: &'g crate::memory::WorkGate,
    permit: crate::memory::Permit<'g>,
    own: usize,
    bytes: &[u8],
    macos_edge: usize,
    options: LoadOptions,
) -> Option<crate::memory::Permit<'g>> {
    match load_weight(own, bytes, macos_edge, options, lightcraft_macraw::available(), gate.usage().1) {
        Some(weight) => {
            drop(permit);
            gate.acquire_priority(weight, crate::memory::is_stopped)
        }
        None => Some(permit),
    }
}

/// The modification time in `meta` as ISO 8601 (see [`ProbeInfo::file_modified`]); `None` when the
/// filesystem doesn't say or the time is before 1970. In the host's time zone, like every date the
/// catalog stores: this is the capture date of a file that carries none of its own.
fn modified_iso(meta: &std::fs::Metadata) -> Option<String> {
    let t = meta.modified().ok()?;
    let secs = i64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    Some(crate::import::local_civil(secs))
}

impl crate::Session {
    /// Install the filesystem file hooks (desktop, CLI, MCP headless), and on macOS the Apple Photos
    /// runner ([`crate::apple_photos::osascript`]; installed, not run).
    pub fn with_fs(mut self) -> Self {
        let (l, p) = fs_hooks();
        self.media.file_loader = Some(l);
        self.media.reduced_loader = Some(fs_reduced_loader());
        self.media.file_probe = Some(p);
        self.media.preview_loader = Some(fs_preview_loader());
        self.media.denoise.loader = Some(fs_pair_loader());
        #[cfg(target_os = "macos")]
        {
            self.apple_photos = Some(crate::apple_photos::osascript());
        }
        self
    }
}
