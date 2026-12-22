//! Real files: probing (dimensions + metadata for import) and loading (decode → linear Rec.2020,
//! oriented, downscaled to the requested level). Standard formats go through `lightcraft-codecs`,
//! camera raws through `lightcraft-raw` (demosaic + DNG colour model).

use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Meta};
use lightcraft_color::cct::xy_to_temp_tint;
use lightcraft_geom::Orientation;
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;
use lightcraft_raster::resample::{Filter, fit};

use lightcraft_raw::dcp::DcpProfile;

use crate::media::{DenoiseSpec, FileLoader, FileProbe, LoadOptions, PairLoader, PreviewLoader, ProbeInfo, ReducedLoader};

mod colour;
mod fs;
mod load;
mod look_cache;
mod macos;
pub(crate) use macos::with_job_cancel;
mod preview;
mod probe;

pub use colour::bin_factor;
pub(crate) use colour::clipped_white;

/// Whether photo `p` edits white balance on the relative scale on this computer ([`Photo::relative_wb_on`]): a photo
/// set to macOS Colour whose raw this Mac's decoder lists edits in Kelvin. (The decoder can still refuse the file: its
/// decoded source then says so, `SourceInfo::relative_wb`.)
pub fn relative_wb(p: &lightcraft_catalog::Photo) -> bool {
    p.relative_wb_on(macos_lists(p))
}

/// Whether photo `p` shows macOS Colour on this computer: it is set to it and this Mac's decoder lists its camera. Such
/// a photo never shows the camera's JPEG while it renders (grid, filmstrip, loupe): it waits for the macOS picture.
pub fn macos_shows(p: &lightcraft_catalog::Photo) -> bool {
    p.develop.profile.camera_colour == lightcraft_develop::CameraColour::Macos && macos_lists(p)
}

/// Whether this computer can make macOS Colour at all (a Mac whose raw decoder has every setting the recipe needs).
pub fn macos_available() -> bool {
    lightcraft_macraw::available()
}

/// What the Mac's raw decoder adds to the cache keys of a photo on macOS Colour (`lightcraft_macraw::cache_key`: the
/// OS build and LightCraft's recipe), so a render made by another macOS build is made again. 0 where macOS Colour is
/// unavailable (the photo renders as Camera Matching there).
pub(crate) fn macos_cache_key() -> u64 {
    #[cfg(test)]
    if let Some(k) = MACOS_KEY_FOR_TESTS.with(std::cell::Cell::get) {
        return k;
    }
    lightcraft_macraw::cache_key()
}

#[cfg(test)]
thread_local! {
    /// A stand-in for [`macos_cache_key`] on this test's thread (another OS build).
    pub(crate) static MACOS_KEY_FOR_TESTS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Whether this computer's raw decoder lists photo `p`'s camera (macOS Colour can make its picture), from the catalog.
pub fn macos_lists(p: &lightcraft_catalog::Photo) -> bool {
    macos::lists(p)
}

/// macOS's as-shot white of photo `id` (Kelvin, tint): from its decoded macOS Colour source, else the catalog's
/// as-shot white when the photo edits in Kelvin here (learnt from such a source). `None` when neither is known: a white
/// set in Kelvin then stays as it is (it renders as shot off macOS Colour, `pipeline::local::effective_wb`).
pub(crate) fn macos_as_shot(s: &crate::Session, id: lightcraft_catalog::PhotoId) -> Option<(f64, f64)> {
    let p = s.catalog.photo(id)?;
    let decoded = s.decoded_source_info(id).filter(|i| !i.relative_wb && i.macos_note.is_none() && i.camera_color.is_none());
    decoded
        .map(|i| (i.as_shot_temp, i.as_shot_tint))
        .or(p.as_shot_wb.filter(|_| !relative_wb(p)))
        .filter(|(t, tint)| t.is_finite() && tint.is_finite())
}
#[cfg(test)]
use fs::quick_image_srgb;
pub use fs::{fs_hooks, fs_pair_loader, fs_reduced_loader};
pub(crate) use load::{DngWhite, WbScaleOf, dng_tone_curve};
pub use load::{load_bytes, load_bytes_decoded, load_bytes_with, load_vec, load_vec_pair, load_vec_reduced, load_vec_with};
#[cfg(test)]
use preview::PLAN_PREFIX;
pub(crate) use preview::decode_raw_preview;
pub use preview::{PreviewRead, embedded_preview_srgb, fs_preview_loader, load_embedded_preview, preview_window};
pub(crate) use probe::embedded_packet;
pub use probe::{embedded_lens, probe_bytes};
#[cfg(test)]
use probe::{meta_of, preview_reason};

/// Sensor clip level (normalised) for highlight reconstruction.
const HIGHLIGHT_CLIP: f32 = 0.99;

/// How a raw's camera RGB becomes the linear Rec.2020 the pipeline takes.
pub(crate) struct CameraColourModel<'a> {
    /// White-balance multipliers (as shot).
    pub wb: [f32; 3],
    /// White-balanced camera RGB → linear Rec.2020: the camera matrix, or a look fitted to the camera's JPEG on top.
    pub matrix: lightcraft_color::Mat3,
    /// Baseline exposure, as a gain.
    pub gain: f32,
    /// A DNG profile's hue/saturation map and look table.
    pub tables: Option<&'a lightcraft_raw::profile::ProfileTables>,
    /// A fitted camera look's hue/saturation table.
    pub hue_sat: Option<&'a crate::camera_preview::HueSat<'a>>,
}

impl CameraColourModel<'_> {
    /// Rebuild sensor-clipped channels; fully clipped highlights become [`clipped_white`] of the matrix, so they
    /// come out of [`Self::apply`] neutral.
    pub fn rebuild_highlights(&self, img: &mut Rgb32f) {
        lightcraft_raw::highlight::reconstruct_with(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix));
    }

    /// [`Self::rebuild_highlights`] for an image whose clipped channels `mask` tells: binned
    /// ([`lightcraft_raw::RawImage::develop_binned_masked`]) or demosaiced at full size
    /// ([`lightcraft_raw::RawImage::develop_balanced_masked`]).
    pub fn rebuild_highlights_masked(&self, img: &mut Rgb32f, mask: &[u8]) {
        lightcraft_raw::highlight::reconstruct_masked(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), mask);
    }

    /// White balance, matrix, tables and baseline exposure, in place.
    pub fn apply(&self, img: &mut Rgb32f) {
        let (wb, m, gain) = (self.wb, self.matrix.to_f32(), self.gain);
        if let (None, Some(hue_sat)) = (self.tables, self.hue_sat) {
            // a fitted camera look: `pixel`, `LANES` pixels at a time so the table step vectorises (same bits)
            const LANES: usize = 16;
            lightcraft_raster::par_rows(&mut img.data, img.width, |_, row| {
                for chunk in row.chunks_mut(LANES) {
                    let mut rgb = [[0.0f32; LANES]; 3];
                    for (l, p) in chunk.iter().enumerate() {
                        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
                        for (i, rgb) in rgb.iter_mut().enumerate() {
                            rgb[l] = (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]) * gain;
                        }
                    }
                    let out = hue_sat.apply_lanes(rgb);
                    for (l, p) in chunk.iter_mut().enumerate() {
                        *p = finite([out[0][l], out[1][l], out[2][l]]);
                    }
                }
            });
            return;
        }
        img.map_in_place(|p| self.pixel(&m, p));
    }

    /// [`Self::apply`] to one pixel; `m` is the matrix as `f32`.
    fn pixel(&self, m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
        let (wb, gain) = (self.wb, self.gain);
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        let rgb = [
            m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
            m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
            m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
        ];
        let rgb = match self.tables {
            Some(tables) => tables.apply(rgb, gain),
            None => rgb.map(|v| v * gain),
        };
        finite(self.hue_sat.map_or(rgb, |h| h.apply(rgb)))
    }
}

/// `rgb` (linear Rec.2020) as decoding leaves it for the stages after: negative channels kept, non-finite ones zero.
/// Near black, negative channels are sensor noise through the colour matrix, and keeping them keeps the noise zero-mean
/// until noise reduction and the output's gamut mapping (which moves a colour toward its luminance until it is in
/// range) deal with it. Clamping each channel at zero here kept only the positive half of every channel's noise:
/// through a saturating camera matrix (red row 3.5, −2.4, −0.1 on a NIKON D780 profile) red and blue have the widest
/// noise, so pushed shadows and dark frames came out magenta (a black frame pushed 4 EV rendered at sRGB (64, 28, 65)
/// in its darkest 40%, (2, 4, 4) without the clamp). Moving each such colour toward its luminance instead still left
/// it pink, at (34, 14, 22): any per-pixel rule that treats pixels by the sign of their noise biases the mean.
fn finite(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Remove Hot Pixels leaves a raw alone when more than this share of its photosites would be replaced (Settings ▸
/// Performance ▸ Hot pixel limit, `app.hotPixelLimit`), as `f64` bits. Process-wide, like the GPU switch.
static HOT_PIXEL_LIMIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(lightcraft_raw::HOT_PIXEL_MAX_SHARE.to_bits());

/// The share of a raw's photosites Remove Hot Pixels may replace (0..1).
pub fn hot_pixel_limit() -> f64 {
    f64::from_bits(HOT_PIXEL_LIMIT.load(std::sync::atomic::Ordering::Relaxed))
}

/// Set [`hot_pixel_limit`]; false (nothing changed) unless `share` is a new value in 0..=1. Sources decoded before
/// keep the old limit: the caller forgets them ([`crate::media::MediaCache::clear_sources`]).
pub fn set_hot_pixel_limit(share: f64) -> bool {
    if !(0.0..=1.0).contains(&share) {
        return false;
    }
    HOT_PIXEL_LIMIT.swap(share.to_bits(), std::sync::atomic::Ordering::Relaxed) != share.to_bits()
}

/// What [`hot_pixel_limit`] adds to the render cache keys of `settings`: nothing at the default limit or when they
/// don't remove hot pixels, so those renders stay valid whatever the limit.
pub fn hot_pixel_key(settings: &lightcraft_develop::DevelopSettings) -> u64 {
    let limit = hot_pixel_limit();
    if !settings.removes_hot_pixels() || limit.to_bits() == lightcraft_raw::HOT_PIXEL_MAX_SHARE.to_bits() {
        return 0;
    }
    limit.to_bits().wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

/// What [`lightcraft_pipeline::spots_keep::spots_after_wb`] (Settings ▸ Performance, `app.spotOrder`) adds to the
/// render cache keys of `settings` when it is `after_wb`: nothing without spots, so those renders stay valid whatever
/// the order; one value per order with spots, so pictures cached before issue #184 (spots after the white balance,
/// keyed with nothing) are never shown in the new order (review F2).
pub fn spot_order_key(settings: &lightcraft_develop::DevelopSettings, after_wb: bool) -> u64 {
    match (settings.spots.is_empty(), after_wb) {
        (true, _) => 0,
        (false, false) => 0x9b05_688c_2b3e_6c1f,
        (false, true) => 0x5be0_cd19_137e_2179,
    }
}

/// What the app's render settings add to the render cache keys of `settings` ([`hot_pixel_key`] and
/// [`spot_order_key`]): every thumbnail, preview and loupe key takes it, so a photo never shows a render made under
/// other app settings.
pub fn render_key(settings: &lightcraft_develop::DevelopSettings) -> u64 {
    hot_pixel_key(settings) ^ spot_order_key(settings, lightcraft_pipeline::spots_keep::spots_after_wb()) ^ transfer_key(settings)
}

/// What the AI Denoise colour transfer of a macOS Colour photo adds to the render cache keys of `settings`
/// ([`crate::camera_preview::colour_transfer::VERSION`]): nothing unless the photo is on macOS Colour with Denoise on,
/// so pictures saved from an older fit (#359: navy night photos) are never shown again, and no other photo renders
/// anew.
pub fn transfer_key(settings: &lightcraft_develop::DevelopSettings) -> u64 {
    if settings.profile.camera_colour != lightcraft_develop::CameraColour::Macos || settings.denoise_amount() <= 0.0 {
        return 0;
    }
    crate::camera_preview::colour_transfer::VERSION.wrapping_mul(0xc2b2_ae3d_27d4_eb4f).rotate_left(17)
}

#[cfg(test)]
pub(crate) mod tests;
