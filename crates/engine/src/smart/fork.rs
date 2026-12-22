//! The fork's additions to `smart.rs`.

use std::path::Path;
use std::sync::Arc;

use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;

use super::{HEADER_MAX, MAGIC, decode_with_offer, encode_for_with_lens_key, is_stale_for, is_valid, read_bounded};

/// The header field that names the colour base baked into the proxy's pixels: `auto` for Camera Matching, `local`
/// for a local camera profile (then [`LOCAL_FIELD`] names it), `macos` for macOS Colour (then [`MACOS_FIELD`] says
/// which version of LightCraft's macOS base made it). A proxy of a photo with the fitted look that has none
/// was written before Camera Matching stopped taking a local profile's colour silently: it is out of date.
pub(super) const BASE_FIELD: &str = "base";

/// The header field that names the local camera profile whose colour is baked into the proxy's pixels
/// (`<id>:<key>`, [`local_stamp`]); absent for every other proxy.
pub(super) const LOCAL_FIELD: &str = "local_profile";

/// The header field with the version of LightCraft's macOS base ([`MACOS_BASE_VERSION`]) a `macos` proxy was made with.
/// The OS build is not recorded: a proxy may be the only copy while its original is offline, so a macOS update never
/// makes one stale.
pub(super) const MACOS_FIELD: &str = "macos_base_version";

/// The version of LightCraft's macOS base (the decoder recipe and the loader's tone fit, `files::macos`): it rises with
/// either, so proxies made before a change are rebuilt from their online originals. The recipe's part is
/// `lightcraft_macraw::RECIPE_VERSION` itself (one number, never bumped apart); bump [`MACOS_FIT_VERSION`] for the fit.
pub const MACOS_BASE_VERSION: u64 = lightcraft_macraw::RECIPE_VERSION as u64 + MACOS_FIT_VERSION;

/// The tone fit's part of [`MACOS_BASE_VERSION`] (`camera_preview::macos_base`): bumped when the fit changes what a macOS
/// Colour picture looks like.
pub const MACOS_FIT_VERSION: u64 = 0;

/// What a photo's smart preview should say about local camera profiles and macOS Colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalWant {
    /// The photo is not on a local profile: a proxy that has the colour of one is out of date.
    No,
    /// On a profile whose file is missing or unusable: whatever the proxy has is kept (it may be the only copy).
    Keep,
    /// On this profile as the file is now: a proxy made with another profile or another content is out of date.
    Is(String),
    /// On macOS Colour, which this computer can make: a proxy with another base, or an older macOS base
    /// ([`MACOS_BASE_VERSION`]), is out of date.
    Macos,
    /// On macOS Colour, which this computer cannot make (not a Mac, a camera its decoder does not list): whatever the
    /// proxy has is kept, and a missing one is not built (it would have Camera Matching's colours, not the photo's).
    MacosElsewhere,
}

/// The header stamp of local profile `id` as its file is now: `<id>:<key>`.
pub fn local_stamp(id: &str, key: u128) -> String {
    format!("{id}:{key:032x}")
}

/// Whether the proxy at `path` has the wrong local-profile colour for what the photo wants ([`LocalWant`]). An
/// unreadable proxy is not stale here ([`is_valid`]'s business), and a missing file never makes one stale.
pub fn is_local_stale(path: &Path, want: &LocalWant) -> bool {
    use std::io::Read;
    if matches!(want, LocalWant::Keep | LocalWant::MacosElsewhere) || !is_valid(path) {
        return false;
    }
    let Ok(f) = std::fs::File::open(path) else { return false };
    let mut head = Vec::with_capacity(1024);
    if f.take(HEADER_MAX).read_to_end(&mut head).is_err() {
        return false;
    }
    let Some(rest) = head.strip_prefix(MAGIC) else { return false };
    let Some(nl) = rest.iter().position(|b| *b == b'\n') else { return false };
    let Some(header) = rest.get(..nl).and_then(|h| serde_json::from_slice::<serde_json::Value>(h).ok()) else { return false };
    let has = header.get(LOCAL_FIELD).and_then(serde_json::Value::as_str);
    let macos = header.get(BASE_FIELD).and_then(serde_json::Value::as_str) == Some("macos");
    match want {
        LocalWant::No => has.is_some() || macos,
        LocalWant::Is(stamp) => has != Some(stamp.as_str()),
        LocalWant::Macos => !macos || header.get(MACOS_FIELD).and_then(serde_json::Value::as_u64).unwrap_or(0) < MACOS_BASE_VERSION,
        LocalWant::Keep | LocalWant::MacosElsewhere => false,
    }
}

/// [`encode`] for a photo on a local camera profile: `local_profile` (`<id>:<key>`, [`local_stamp`]) is recorded in the
/// header, because the proxy's pixels carry that profile's colour.
pub fn encode_stamped(img: &Rgb32f, info: Option<&SourceInfo>, local_profile: Option<&str>) -> Result<Vec<u8>, String> {
    encode_for(img, info, &local_profile.map_or(LocalWant::No, |stamp| LocalWant::Is(stamp.to_owned())))
}

/// [`encode`] with the colour base `want` names in the header: a local profile's stamp, or `macos` and
/// [`MACOS_BASE_VERSION`] for a proxy made from the macOS base; `auto` otherwise.
pub fn encode_for(img: &Rgb32f, info: Option<&SourceInfo>, want: &LocalWant) -> Result<Vec<u8>, String> {
    encode_for_with_lens_key(img, info, want, crate::lens_profiles::cache_key())
}

/// Whether a header names its colour base ([`BASE_FIELD`]) as `auto`, `local` or `macos`.
pub(super) fn header_has_base(head: &serde_json::Value) -> bool {
    matches!(head.get(BASE_FIELD).and_then(serde_json::Value::as_str), Some("auto" | "local" | "macos"))
}

/// Whether the proxy at `path` can stand in for a photo's online original while it is edited (Smart Previews for editing):
/// complete, written by the current encoding and camera-look fit (`look`: the photo takes the per-file look), and made
/// with the colour `want` names. A stale proxy is not one: unlike an offline original's, it is never used, only rebuilt.
pub fn current_for(path: &Path, look: bool, want: &LocalWant) -> bool {
    !matches!(want, LocalWant::Keep | LocalWant::MacosElsewhere) && is_valid(path) && !is_stale_for(path, look) && !is_local_stale(path, want)
}

/// Load the proxy at `path` to edit from it while its original can be read (Smart Previews for editing): like [`load`],
/// with the Profile-picker flags of the original, so the photo is offered the same Profile choices. A proxy that stored
/// none (written before [`ENCODE_VERSION`] 4) is an error: it is not used for editing.
pub fn load_for_editing(path: &Path) -> Result<crate::media::DecodedSource, String> {
    let b = read_bounded(path)?;
    let (image, camera_tone, info, offer) = decode_with_offer(&b)?;
    let (Some(mut info), Some((colorimetric, macos_offered))) = (info, offer) else {
        return Err(format!("{}: no stored facts", path.display()));
    };
    info.colorimetric = colorimetric;
    info.macos_offered = macos_offered;
    Ok(crate::media::DecodedSource {
        image: Arc::new(image),
        info: Some(info),
        camera_tone,
        denoised: None,
        camera_profile: None,
        outliers: false,
        lens: None,
        from_proxy: true,
        edit_proxy: true,
        reduced: false,
        options: Default::default(),
        paired: false,
    })
}
