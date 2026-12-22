//! The fork's tests of `lib.rs`.

use super::*;

/// Upstream's prompt cache, on the fork's `Sam3` (whose text encoder lives there, not in the detector): a prompt
/// among the last [`TEXT_CACHE`] gives the same tensor again, the least recently used one is computed again.
#[test]
fn prompt_features_are_kept_for_the_latest_prompts() {
    let Some(dir) = std::env::var_os("LIGHTCRAFT_SAM3_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|d| is_model_dir(d)) else {
        lightcraft_testkit::skip!(Model, "SAM 3 not installed (set LIGHTCRAFT_SAM3_DIR)");
        return;
    };
    let mut m = Sam3::load_on(&dir, Device::Cpu).unwrap();
    let prompts: Vec<(String, (Vec<u32>, Vec<bool>))> =
        (0..=TEXT_CACHE).map(|i| format!("{i} people")).map(|p| (p.clone(), m.tokens(&p).unwrap())).collect();
    let mut features = |i: usize| m.candle_text_features(&prompts[i].0, &prompts[i].1.0, &prompts[i].1.1, false).unwrap();
    let first = features(0);
    assert_eq!(features(0).id(), first.id());
    let second = features(1);
    for i in 2..TEXT_CACHE {
        features(i);
    }
    assert_eq!(features(0).id(), first.id(), "prompt 0 is the latest one now");
    // one more prompt drops the least recently used, prompt 1, which is computed again
    features(TEXT_CACHE);
    assert_eq!(features(0).id(), first.id());
    let again = features(1);
    assert_ne!(again.id(), second.id());
    assert_eq!(again.flatten_all().unwrap().to_vec1::<f32>().unwrap(), second.flatten_all().unwrap().to_vec1::<f32>().unwrap());
}

/// Core ML that is missing or does not load: Automatic goes on to candle (here candle's own error about the short
/// checkpoint, not Core ML's), Core ML only is a Core ML error. No panic; runs everywhere (off the Mac Core ML is
/// unavailable).
#[test]
fn missing_or_damaged_core_ml_falls_back_to_candle() {
    let root = std::env::temp_dir().join(format!("lc-sam3-coreml-fallback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("sam3");
    std::fs::create_dir_all(&dir).unwrap();
    let header = r#"{"detector_model.vision_encoder.backbone.embeddings.patch_embeddings.projection.weight":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#;
    std::fs::rename(weights::tests::write("coreml-fallback", header, 8), dir.join(WEIGHTS_FILE)).unwrap();
    std::fs::write(dir.join("vocab.json"), "{}").unwrap();
    std::fs::write(dir.join("merges.txt"), "").unwrap();
    let check = |what: &str| {
        let e = Sam3::load_with(&dir, Device::Cpu, Runtime::Automatic).err().unwrap();
        assert!(!matches!(e, Error::CoreMl(_)), "{what}, Automatic: candle's error, not {e}");
        let e = Sam3::load_with(&dir, Device::Cpu, Runtime::CoreMl).err().unwrap();
        assert!(matches!(e, Error::CoreMl(_)), "{what}, Core ML only: {e}");
    };
    check("no packages");
    // folders that are not models
    for part in coreml::Part::ALL {
        let (package, _) = coreml::paths(&root.join(coreml::FOLDER), part);
        std::fs::create_dir_all(package.join("Data/com.apple.CoreML")).unwrap();
        std::fs::write(package.join("Manifest.json"), b"not a manifest").unwrap();
    }
    assert!(coreml::installed(&dir));
    check("damaged packages");
    let _ = std::fs::remove_dir_all(root);
}
