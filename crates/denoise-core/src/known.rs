//! The denoise models LightCraft knows about: what each one is, who may use it, and where to fetch it.
//!
//! None is part of LightCraft. A model with an address here can be downloaded when the user asks and has accepted
//! its terms; anything else is brought by the user as an `.onnx` file with a `denoise-model.json` beside it.

#[cfg(any(feature = "rawnind-model", feature = "lightcraft-model", test))]
use crate::licence::{Commercial, Licence};

use crate::manifest::DenoiserManifest;
#[cfg(any(feature = "rawnind-model", feature = "lightcraft-model", test))]
use crate::manifest::{Domain, Gain};

/// A known model, and how to get it.
pub struct Known {
    pub manifest: DenoiserManifest,
    /// What to fetch (an archive or the `.onnx` itself); `None` when the user must bring the file.
    pub download: Option<Download>,
    /// The `.onnx` inside the downloaded archive (`None`: the download is the `.onnx`).
    pub entry: Option<&'static str>,
}

// Keep the darktable export's identity for existing installations and local imports.
#[cfg(feature = "rawnind-model")]
const DARKTABLE_ARCHIVE_SHA256: &str = "d71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af";

#[cfg(any(feature = "rawnind-model", test))]
fn rawnind_bayer() -> Known {
    let manifest = DenoiserManifest {
        id: "rawnind-bayer".into(),
        name: "RawNIND UtNet2 (Bayer)".into(),
        version: "1.0".into(),
        licence: Licence {
            name: "CC-BY-4.0 OR GPL-3.0".into(),
            commercial: Commercial::Yes,
            url: Some("https://creativecommons.org/licenses/by/4.0/".into()),
            notice: "RawNIND by Benoit Brummer. Its author licenses these weights under your choice of Creative Commons \
                     Attribution 4.0 (CC BY 4.0) or the GNU General Public License v3; LightCraft uses them under CC BY 4.0. \
                     This file is an ONNX conversion of the author's checkpoint \
                     made by the darktable-ai project and packed in its release archive. \
                     You may use the weights for any purpose, commercial work included. If you pass the model file on, credit the author (RawNIND by Benoit \
                     Brummer), name the licence with a link to it (creativecommons.org/licenses/by/4.0) and say whether \
                     you changed the file."
                .into(),
        },
        source: Some("https://github.com/darktable-org/darktable-ai/tree/master/models/rawdenoise-nind".into()),
        sha256: Some("da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901".into()),
        size_bytes: Some(31_056_425),
        // shown after "Trained on:"
        provenance: "RawNIND, real photographs of the same scenes taken noisy and clean (images CC BY 4.0 and CC0, \
                     published on Wikimedia Commons and by the University of Louvain). Dataset and model by Benoit Brummer; \
                     papers by Benoit Brummer and Christophe De Vleeschouwer: Joint Denoising, Demosaicing, and Compression: \
                     A Recommended Paradigm for Learning-Based Image Workflows (EUVIP 2026), and arXiv 2501.08924."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 512,
        overlap: 64,
        gain: Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 },
    };
    Known { manifest, download: None, entry: Some("model_bayer.onnx") }
}

#[cfg(any(feature = "rawnind-model", test))]
fn rawnind_bayer_rawmakase() -> Known {
    const REPOSITORY: &str = "https://huggingface.co/pch/rawmakase-models";
    const REVISION: &str = "ce76dbfa066e6eafb1162048613534ae204346b3";
    const SHA256: &str = "5111f19a66a9377002e2ff4ca87de8e3303085b33e6dc11746e42ce811bf6cc1";
    const SIZE: u64 = 31_057_086;
    let manifest = DenoiserManifest {
        id: "rawnind-bayer-rawmakase".into(),
        name: "RawNIND UtNet2 (Bayer, checkpoint 4350000)".into(),
        version: "4350000-ce76dbf".into(),
        licence: Licence {
            name: "CC-BY-4.0".into(),
            commercial: Commercial::Yes,
            url: Some("https://creativecommons.org/licenses/by/4.0/".into()),
            notice: "RawNIND UtNet2 by Benoit Brummer (UCLouvain), licensed under CC BY 4.0 \
                     (https://creativecommons.org/licenses/by/4.0/). RAWmakase converted checkpoint 4350000 from PyTorch to ONNX \
                     with unchanged weights. If you redistribute the file, give credit, link the licence and indicate any changes. \
                     Provided as is, without warranties. The model page links to the full attribution notice."
                .into(),
        },
        source: Some(format!("{REPOSITORY}/blob/{REVISION}/rawnind-utnet2-bayer/MODEL_CARD.md")),
        sha256: Some(SHA256.into()),
        size_bytes: Some(SIZE),
        provenance: "RawNIND dataset (https://doi.org/10.14428/DVN/DEQCIM). Bayer UtNet2 by Benoit Brummer; \
                     research by Benoit Brummer and Christophe De Vleeschouwer (EUVIP 2026, https://arxiv.org/abs/2501.08924)."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 512,
        overlap: 64,
        gain: Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 },
    };
    let download = Download {
        id: manifest.id.clone(),
        url: format!("{REPOSITORY}/resolve/{REVISION}/rawnind-utnet2-bayer/model_bayer.onnx"),
        fallbacks: Vec::new(),
        file_name: "model_bayer.onnx".into(),
        size_bytes: SIZE,
        sha256: SHA256.into(),
    };
    Known { manifest, download: Some(download), entry: None }
}

/// Only files of a catalogued size need hashing to identify a known model.
pub fn matches_known_file_size(bytes: u64) -> bool {
    (cfg!(feature = "rawnind-model") && bytes == 57_700_134) || all().into_iter().any(|k| k.manifest.size_bytes == Some(bytes))
}

/// Identify an archive supported by the local file installer.
pub fn by_archive_sha256(sha256: &str) -> Option<Known> {
    #[cfg(feature = "rawnind-model")]
    {
        (sha256 == DARKTABLE_ARCHIVE_SHA256).then(rawnind_bayer)
    }
    #[cfg(not(feature = "rawnind-model"))]
    {
        let _ = sha256;
        None
    }
}

/// Where LightCraft's own model is downloaded from first: a release asset of the project (the maintainers upload the
/// file there; until they do, this address fails and the next one is used).
pub const LIGHTCRAFT_BAYER_URL: &str = "https://github.com/storytold/lightcraft/releases/download/denoise-model-0.1.0/lightcraft-bayer-0.1.0.onnx";

/// The second source, used when the first fails: radfilms.com.au, the trainer's site, serving the same file. Its size
/// and SHA-256 (below) are checked whichever source served it.
pub const LIGHTCRAFT_BAYER_FALLBACK_URL: &str = "https://radfilms.com.au/lightcraft/models/lightcraft-bayer-0.1.0.onnx";

/// The environment variable that replaces both sources with one (an `https://` address), so a build or a maintainer
/// can host the same file elsewhere. There is no other source.
pub const LIGHTCRAFT_BAYER_URL_ENV: &str = "LIGHTCRAFT_DENOISE_MODEL_URL";

/// The addresses LightCraft's own model is fetched from, in order: [`LIGHTCRAFT_BAYER_URL_ENV`] alone when it holds
/// an `https://` address, else [`LIGHTCRAFT_BAYER_URL`] then [`LIGHTCRAFT_BAYER_FALLBACK_URL`].
pub fn lightcraft_bayer_urls() -> Vec<String> {
    urls_or_default(std::env::var(LIGHTCRAFT_BAYER_URL_ENV).ok().as_deref())
}

fn urls_or_default(set: Option<&str>) -> Vec<String> {
    match set.map(str::trim) {
        Some(u) if u.starts_with("https://") && u.len() > "https://".len() && !u.contains(char::is_whitespace) => vec![u.to_string()],
        _ => vec![LIGHTCRAFT_BAYER_URL.to_string(), LIGHTCRAFT_BAYER_FALLBACK_URL.to_string()],
    }
}
/// SHA-256 and size of that `.onnx` (`tools/denoise-train/export.py` prints both).
#[cfg(any(feature = "lightcraft-model", test))]
const LIGHTCRAFT_BAYER_SHA256: &str = "abd3c4cdea163b27439cefae8972a21755510bce18ee036e991d20cf3247dea9";
#[cfg(any(feature = "lightcraft-model", test))]
const LIGHTCRAFT_BAYER_BYTES: u64 = 31_091_398;

/// LightCraft's own Bayer denoiser: a U-Net trained by LightCraft contributors with `tools/denoise-train` on CC0 raw
/// samples from raw.pixls.us with synthetic, calibrated sensor noise. The weights are MIT OR Apache-2.0, like
/// LightCraft; the download is the `.onnx` itself.
#[cfg(any(feature = "lightcraft-model", test))]
fn lightcraft_bayer() -> Known {
    lightcraft_bayer_from(lightcraft_bayer_urls())
}

/// [`lightcraft_bayer`] fetched from `urls`, in order (the first is the download's address, the rest its fallbacks).
#[cfg(any(feature = "lightcraft-model", test))]
fn lightcraft_bayer_from(urls: Vec<String>) -> Known {
    let manifest = DenoiserManifest {
        id: "lightcraft-bayer".into(),
        name: "LightCraft Denoise (Bayer)".into(),
        version: "0.1.0".into(),
        licence: Licence {
            name: "MIT OR Apache-2.0".into(),
            commercial: Commercial::Yes,
            url: Some("https://github.com/storytold/lightcraft/blob/main/LICENSE-MIT".into()),
            notice: "LightCraft's own denoise model, trained by the LightCraft contributors. The weights are licensed MIT OR \
                     Apache-2.0, like LightCraft: you may use them for any purpose, including commercial work, and pass them on \
                     with this notice. Training pictures: low-ISO raw samples from raw.pixls.us, each dedicated to the public \
                     domain (CC0) by its contributor; thank you."
                .into(),
        },
        source: Some("https://github.com/storytold/lightcraft/tree/main/tools/denoise-train".into()),
        sha256: Some(LIGHTCRAFT_BAYER_SHA256.into()),
        size_bytes: Some(LIGHTCRAFT_BAYER_BYTES),
        provenance: "Trained by LightCraft contributors with LightCraft's open training tools (tools/denoise-train) on clean \
                     low-ISO raw photos published on raw.pixls.us under CC0, with synthetic sensor noise calibrated on real \
                     cameras (numbers only). No photos with other licences were used."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 512,
        overlap: 64,
        gain: Gain::None,
    };
    let mut urls = urls.into_iter();
    let download = Download {
        id: manifest.id.clone(),
        url: urls.next().unwrap_or_else(|| LIGHTCRAFT_BAYER_URL.to_string()),
        fallbacks: urls.collect(),
        file_name: "lightcraft-bayer-0.1.0.onnx".into(),
        size_bytes: LIGHTCRAFT_BAYER_BYTES,
        sha256: LIGHTCRAFT_BAYER_SHA256.into(),
    };
    Known { manifest, download: Some(download), entry: None }
}

/// Every model LightCraft knows (none in a default build: each is offered by its own feature).
pub fn all() -> Vec<Known> {
    Vec::from([
        #[cfg(feature = "lightcraft-model")]
        lightcraft_bayer(),
        #[cfg(feature = "rawnind-model")]
        rawnind_bayer_rawmakase(),
        #[cfg(feature = "rawnind-model")]
        rawnind_bayer(),
    ])
}

/// The known model with this id.
pub fn find(id: &str) -> Option<Known> {
    all().into_iter().find(|k| k.manifest.id == id)
}

/// The known model whose `.onnx` has this SHA-256.
pub fn by_sha256(sha256: &str) -> Option<DenoiserManifest> {
    all().into_iter().map(|k| k.manifest).find(|m| m.sha256.as_deref() == Some(sha256))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub id: String,
    pub url: String,
    /// Further sources of the same file, tried in order when the one before fails (unreachable, refused, or a file
    /// whose size or SHA-256 isn't this one's). The file is kept only when its SHA-256 is [`Download::sha256`].
    pub fallbacks: Vec<String>,
    /// The name the file is kept under while it waits for the user to accept its terms.
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

pub fn host(url: &str) -> &str {
    url.strip_prefix("https://").and_then(|r| r.split('/').next()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::validate;

    #[cfg(feature = "rawnind-model")]
    #[test]
    fn the_bayer_offer_keeps_the_legacy_file_import_identity() {
        let legacy = by_archive_sha256(DARKTABLE_ARCHIVE_SHA256).unwrap();
        let old_onnx = by_sha256(legacy.manifest.sha256.as_deref().unwrap()).unwrap();
        // (a build with LightCraft's own model offers that one too)
        let mut offers = all().into_iter().filter(|model| model.download.is_some() && model.manifest.id.starts_with("rawnind"));
        let offer = offers.next().unwrap();
        assert!(offers.next().is_none());
        assert_eq!(old_onnx, legacy.manifest);
        assert!(find(&old_onnx.id).unwrap().download.is_none());
        assert_ne!(offer.manifest.id, old_onnx.id);
        let downloaded = by_sha256(&offer.download.unwrap().sha256).unwrap();
        assert_eq!(downloaded, offer.manifest);
    }

    #[test]
    fn known_models_are_valid_unique_and_downloaded_over_https() {
        let all = all();
        assert_eq!(all.is_empty(), !cfg!(any(feature = "rawnind-model", feature = "lightcraft-model")));
        validate(&rawnind_bayer().manifest).unwrap();
        validate(&lightcraft_bayer().manifest).unwrap();
        validate(&rawnind_bayer_rawmakase().manifest).unwrap();
        for (i, k) in all.iter().enumerate() {
            validate(&k.manifest).unwrap();
            assert!(all.iter().skip(i + 1).all(|o| o.manifest.id != k.manifest.id), "unique ids");
            assert!(!k.manifest.licence.name.is_empty() && !k.manifest.licence.notice.is_empty(), "terms are shown before use");
            if let Some(d) = &k.download {
                assert_eq!(d.id, k.manifest.id);
                assert!(d.url.starts_with("https://") && d.sha256.len() == 64 && d.size_bytes > 0);
                // a name that cannot leave the staging folder
                assert!(!d.file_name.contains(['/', '\\']) && !d.file_name.starts_with('.'));
            }
            // a model that may not be used commercially is never offered for download
            if k.manifest.licence.commercial == Commercial::No {
                assert!(k.download.is_none(), "{}", k.manifest.id);
            }
        }
        assert_eq!(find("rawnind-bayer").is_some(), cfg!(feature = "rawnind-model"));
        assert_eq!(find("lightcraft-bayer").is_some(), cfg!(feature = "lightcraft-model"));
        assert!(find("nothing").is_none());
        // CC BY 4.0 is the option we use: it allows any use and asks for credit, a licence link and a note of changes,
        // which the terms give (#1760)
        let rawnind = rawnind_bayer_rawmakase().manifest;
        assert!(rawnind.licence.name.starts_with("CC-BY-4.0") && rawnind.licence.commercial == Commercial::Yes);
        assert!(rawnind.licence.notice.contains("Benoit Brummer") && rawnind.provenance.contains("Benoit Brummer"));
        assert_eq!(
            by_sha256("da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901").map(|m| m.id),
            if cfg!(feature = "rawnind-model") { Some("rawnind-bayer".into()) } else { None }
        );
    }

    #[test]
    fn lightcraft_model_is_permissive_and_its_download_is_the_onnx_it_names() {
        let k = lightcraft_bayer();
        let (m, d) = (&k.manifest, k.download.as_ref().unwrap());
        crate::manifest::validate(m).unwrap();
        assert_eq!(m.licence.commercial, Commercial::Yes);
        assert_eq!(m.licence.name, "MIT OR Apache-2.0");
        assert!(m.provenance.contains("CC0") && m.licence.notice.contains("CC0"), "the data credit is shown");
        // the download is the model file itself, so its hash and size are the manifest's
        assert!(k.entry.is_none());
        assert_eq!(m.sha256.as_deref(), Some(d.sha256.as_str()));
        assert_eq!(m.size_bytes, Some(d.size_bytes));
        assert!(d.url.starts_with("https://") && d.file_name.ends_with(".onnx"));
        assert_eq!(m.gain, Gain::None);
    }

    #[test]
    fn the_model_comes_from_the_project_then_its_mirror_or_one_address_given() {
        let both = vec![LIGHTCRAFT_BAYER_URL.to_string(), LIGHTCRAFT_BAYER_FALLBACK_URL.to_string()];
        assert_eq!(urls_or_default(None), both);
        assert_eq!(host(LIGHTCRAFT_BAYER_URL), "github.com");
        assert_eq!(host(LIGHTCRAFT_BAYER_FALLBACK_URL), "radfilms.com.au");
        // one address given replaces both: no silent second source
        assert_eq!(urls_or_default(Some("https://example.org/m.onnx")), vec!["https://example.org/m.onnx".to_string()]);
        assert_eq!(urls_or_default(Some("http://example.org/m.onnx")), both, "only https");
        assert_eq!(urls_or_default(Some("https://")), both);
        assert_eq!(urls_or_default(Some("https://a b")), both);
        // (not `lightcraft_bayer()`: it reads LIGHTCRAFT_DENOISE_MODEL_URL, which a maintainer testing a copy of
        // their own may have set)
        let k = lightcraft_bayer_from(urls_or_default(None));
        let d = k.download.as_ref().unwrap();
        assert_eq!((d.url.as_str(), d.fallbacks.as_slice()), (LIGHTCRAFT_BAYER_URL, &[LIGHTCRAFT_BAYER_FALLBACK_URL.to_string()][..]));
        let own = lightcraft_bayer_from(urls_or_default(Some("https://example.org/m.onnx")));
        let d = own.download.as_ref().unwrap();
        assert_eq!((d.url.as_str(), d.fallbacks.len()), ("https://example.org/m.onnx", 0), "one address given: no other source");
        // the same file wherever it comes from: both end in its name
        assert!(both.iter().all(|u| u.ends_with(&format!("/{}", d.file_name))));
        assert!(!lightcraft_bayer().manifest.licence.notice.contains("  "), "one space between words");
    }
}
