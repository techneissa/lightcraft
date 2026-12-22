//! The fork's additions to `load.rs`.

use super::super::macos::Backend;
use super::super::{DenoiseSpec, Filter, LoadOptions, Rgb32f, SourceInfo, fit, macos};
use super::load_bytes_now;
use crate::media::RawDecode;

/// [`load_vec`] with the photo's settings the decode depends on, decoding a raw file as `with` says.
pub fn load_vec_with(bytes: Vec<u8>, max_edge: usize, options: LoadOptions, with: RawDecode<'_>) -> Result<(Rgb32f, SourceInfo), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, false, options, with, &macos::System).map(|(img, _, info, _)| (img, info))
    })
}

/// The filesystem loaders' decode of `path`, whose `bytes` were read: as [`load_vec_with`], [`load_vec_reduced`]
/// (`allow_reduced`) and [`load_vec_pair`] (`denoise`), with the job's cancel flag and, for macOS Colour, the decoder
/// reading the file itself once its bytes are let go (`macos::FileJob`).
pub(crate) fn load_file(
    path: &std::path::Path,
    bytes: Vec<u8>,
    max_edge: usize,
    denoise: Option<&DenoiseSpec>,
    allow_reduced: bool,
    options: LoadOptions,
    with: RawDecode<'_>,
) -> Result<Loaded, String> {
    let job = macos::FileJob::current(path);
    rayon::scope(move |_| load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, denoise, allow_reduced, options, with, &job))
}

/// A decoded picture, its denoised twin, the source facts, and whether a reduced copy was developed.
pub(in crate::files) type Loaded = (Rgb32f, Option<Rgb32f>, SourceInfo, bool);

/// Why a macOS Colour source was not made, and the raw's bytes when they are still here (`None` after the decoder read
/// the file from its path: the caller reads it again for the Camera Matching decode).
pub(super) type NoMacos<'a> = (lightcraft_pipeline::MacosUnavailable, Option<std::borrow::Cow<'a, [u8]>>);

/// The macOS Colour source of the raw in `bytes` (`files::macos`): its base fitted to `max_edge`, upright, no twin.
/// Everything read from the bytes (header, camera JPEG, lens) is read first; a load with a path ([`Backend::path`])
/// then lets its own copy of the file go and has the decoder read the file.
pub(super) fn macos_source<'a>(bytes: std::borrow::Cow<'a, [u8]>, max_edge: usize, backend: &dyn Backend) -> Result<Loaded, NoMacos<'a>> {
    use lightcraft_pipeline::MacosUnavailable;
    let t0 = web_time::Instant::now();
    let Ok(info) = lightcraft_raw::probe_info(&bytes) else { return Err((MacosUnavailable::Unreadable, Some(bytes))) };
    let ready = match macos::prepare(&bytes, &info, backend) {
        Ok(ready) => ready,
        Err(why) => return Err((why, Some(bytes))),
    };
    // the camera JPEG the tone is fitted to, small, read before the decoder runs
    let reference = crate::camera_preview::base_reference(&bytes);
    let lens = crate::lens_profiles::for_raw(&info, || lightcraft_meta::extract(&bytes));
    let path = backend.path().filter(|_| matches!(bytes, std::borrow::Cow::Owned(_)));
    let base = match path {
        Some(path) => {
            drop(bytes);
            macos::render_base(&ready, lightcraft_macraw::Input::Path(path), max_edge, backend).map_err(|why| (why, None))?
        }
        None => match macos::render_base(&ready, lightcraft_macraw::Input::Bytes { data: &bytes, uti: ready.uti() }, max_edge, backend) {
            Ok(base) => base,
            Err(why) => return Err((why, Some(bytes))),
        },
    };
    let rendered = t0.elapsed();
    let look = reference.as_ref().and_then(|r| crate::camera_preview::fit_base_tone(r, info.orientation, &base.image));
    if lightcraft_pipeline::profiling() {
        let fit = if look.is_some() { "tone fit accepted" } else { "tone fit refused" };
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        eprintln!(
            "[profile] raw source {}×{} (max {max_edge}): macos {:.1} ms, {fit} {:.1} ms",
            base.image.width,
            base.image.height,
            ms(rendered),
            ms(t0.elapsed().saturating_sub(rendered))
        );
    }
    let source = macos::source_info(&base, lens);
    let (img, camera_tone) = macos::toned(base.image, look);
    let source = SourceInfo { camera_tone, ..source };
    // (the decoder already scaled it; a size gate rounding can leave it a pixel long)
    let img = if img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Box) } else { img };
    Ok((img, None, source, false))
}

/// Whether the starting colour of `raw` is fitted to its camera JPEG at all (else it comes from the file's own colour
/// matrices and tone curve, and there is no fit to keep): it has no colour matrices of its own, or it is a DNG whose
/// tone is fitted (`camera_preview::dng_tone_eligible`).
pub(super) fn fitted_at_all(raw: &lightcraft_raw::RawImage) -> bool {
    let t = lightcraft_raw::color::camera_transform(raw, lightcraft_raw::color::as_shot_white_xy(raw));
    t.matrix_is_fallback || crate::camera_preview::dng_tone_eligible(raw, &t)
}

/// How a raw starts loading with the starting colour asked for.
pub(super) enum MacosStart {
    /// macOS's decoder made the picture.
    Done(Box<Loaded>),
    /// The raw is decoded here: why macOS Colour can't be used (the photo renders as Camera Matching and says so), or
    /// macOS's small picture both developments are fitted to.
    Decode(Option<lightcraft_pipeline::MacosUnavailable>, Option<macos::TransferTarget>),
}

/// macOS Colour: the Mac's decoder makes the picture from the file's header alone (the mosaic is never unpacked); when
/// it cannot, the photo is decoded as Camera Matching and says why.
/// (With AI Denoise on, the denoised picture can only come from LightCraft's develop: both pictures are then developed
/// here and carried over to macOS's colours, fitted to a small picture of macOS's, `macos::transfer_for`.)
/// (Not for an imported camera profile, which replaces the raw's colour model: macOS's decoder can't apply it, so the
/// photo develops here with the profile.)
pub(super) fn start_macos(
    bytes: &mut std::borrow::Cow<'_, [u8]>,
    max_edge: usize,
    denoised: bool,
    colour: lightcraft_develop::CameraColour,
    backend: &dyn Backend,
) -> Result<MacosStart, String> {
    Ok(match colour {
        lightcraft_develop::CameraColour::Macos if denoised => {
            let t = web_time::Instant::now();
            match macos::transfer_target(bytes, backend) {
                Ok(target) => {
                    if lightcraft_pipeline::profiling() {
                        eprintln!(
                            "[profile] macOS Colour with AI Denoise: macOS picture at {} px {:.1} ms",
                            macos::TRANSFER_EDGE,
                            t.elapsed().as_secs_f64() * 1e3
                        );
                    }
                    MacosStart::Decode(None, Some(target))
                }
                Err(_) if macos::cancelled(backend) => return Err("cancelled".into()),
                Err(why) => MacosStart::Decode(Some(why), None),
            }
        }
        lightcraft_develop::CameraColour::Macos => match macos_source(std::mem::take(bytes), max_edge, backend) {
            Ok(found) => MacosStart::Done(Box::new(found)),
            Err((why, back)) => {
                if macos::cancelled(backend) {
                    return Err("cancelled".into());
                }
                *bytes = match (back, backend.path()) {
                    (Some(back), _) => back,
                    (None, Some(path)) => macos::reread(path)?,
                    (None, None) => return Err("the raw's bytes are gone".into()),
                };
                MacosStart::Decode(Some(why), None)
            }
        },
        _ => MacosStart::Decode(None, None),
    })
}
