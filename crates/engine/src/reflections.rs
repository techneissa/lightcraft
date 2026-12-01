//! Local reflection correction: a small, source-bound linear Rec.2020 delta grid.
//! The original is never rewritten. Rendering, history, thumbnails and exports use the same delta.
use lightcraft_develop::Reflection;
use lightcraft_preview::Hash128;
use lightcraft_raster::Rgb32f;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(not(target_arch = "wasm32"))]
pub mod area;
#[cfg(not(target_arch = "wasm32"))]
pub mod dirs;
pub mod glare;
#[cfg(not(target_arch = "wasm32"))]
pub mod highlights;
mod shared_models;
pub mod tiles;

const MAGIC: &[u8; 8] = tiles::MAGIC_V1;
/// A corrected picture: the settings, the picture it corrects and the result, both held weakly.
type Mix = (Reflection, Weak<Rgb32f>, Weak<Rgb32f>);
/// Most corrected pictures [`Cache::mix`] remembers.
const MIXES: usize = 8;
#[derive(Default)]
struct Cache {
    grids: HashMap<String, Arc<Vec<tiles::Tile>>>,
    /// The corrected pictures still alive, one per source picture (the loupe's, a thumbnail's, a draft's): renders of
    /// the same picture get the same image, so the view's kept stages, keyed by the image, stay valid. A thumbnail render
    /// between two loupe renders used to replace the one remembered, and the loupe's next render corrected the photo
    /// again and redid every GPU stage, the retouching included (issue #373).
    mix: Vec<Mix>,
    /// The last corrected picture, held so it outlives its render (as the single cached one always did).
    last: Option<Arc<Rgb32f>>,
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

pub fn identity(key: Option<Hash128>) -> String {
    key.map(|k| format!("{k:?}")).unwrap_or_default()
}

/// Zero strength is exactly the unchanged input, including HDR values above white.
pub fn apply(
    src: &Arc<Rgb32f>,
    r: &Reflection,
    key: Option<Hash128>,
    mattes: Option<&lightcraft_pipeline::masks::Mattes>,
) -> Result<Arc<Rgb32f>, String> {
    if !r.enabled || r.amount == 0.0 || r.correction.is_empty() {
        return Ok(src.clone());
    }
    if src.width == 0 || src.height == 0 || src.width.checked_mul(src.height) != Some(src.data.len()) {
        return Err("Invalid reflection source dimensions".into());
    }
    if !r.amount.is_finite() || !(0.0..=100.0).contains(&r.amount) {
        return Err("Invalid reflection strength".into());
    }
    if r.source_key.is_empty() || r.source_key != identity(key) {
        return Err("The photo changed. Recalculate or reset reflection removal.".into());
    }
    let mut cache = CACHE.get_or_init(Default::default).lock().map_err(|_| "Reflection cache unavailable")?;
    if ![r.left, r.top, r.right, r.bottom, r.detail_protection].iter().all(|v| v.is_finite() && (0.0..=100.0).contains(v))
        || (r.limit_region && (r.left >= r.right || r.top >= r.bottom))
    {
        return Err("Invalid reflection protection area".into());
    }
    let kept = cache
        .mix
        .iter()
        .filter(|(settings, input, _)| settings == r && input.upgrade().is_some_and(|x| Arc::ptr_eq(&x, src)))
        .find_map(|(_, _, output)| output.upgrade());
    if let Some(output) = kept {
        return Ok(output);
    }
    let grid = match cache.grids.get(&r.correction) {
        Some(g) => g.clone(),
        None => {
            let g = Arc::new(tiles::read(&r.correction)?);
            if cache.grids.len() >= 8 {
                cache.grids.clear();
            }
            cache.grids.insert(r.correction.clone(), g.clone());
            g
        }
    };
    let sky = if r.protect_sky {
        let small = lightcraft_raster::resample::fit(src, 384, 384, lightcraft_raster::resample::Filter::Lanczos3);
        let frame = lightcraft_pipeline::frame_for(&small, &Default::default(), &Default::default(), false);
        let alpha = lightcraft_pipeline::masks::shape_alpha(
            &lightcraft_develop::MaskShape::sky(),
            &frame,
            small.width,
            small.height,
            &small,
            &small.map(lightcraft_pipeline::local::log_lum),
            0.0,
            mattes,
        );
        Some(lightcraft_raster::resample::resize(&alpha, src.width, src.height, lightcraft_raster::resample::Filter::Bilinear))
    } else {
        None
    };
    let mut image = (**src).clone();
    let amount = r.amount as f32 / 100.0;
    let correct = Correct { r, amount, sky: sky.as_ref(), width: src.width, height: src.height };
    // Fork feature (fork/glare-highlights.md): each tile covers its own box (the whole photo for a v1 file)
    for tile in grid.iter() {
        let Some([x0, y0, x1, y1]) = tile.pixel_box(src.width, src.height) else { continue };
        let resized = lightcraft_raster::resample::resize(&tile.grid, x1 - x0, y1 - y0, lightcraft_raster::resample::Filter::Bilinear);
        for (k, delta) in resized.data.iter().enumerate() {
            let i = (y0 + k / resized.width) * src.width + x0 + k % resized.width;
            let Some(pixel) = image.data.get_mut(i) else { continue };
            correct.pixel(pixel, delta, i);
        }
    }
    let image = Arc::new(image);
    // (a picture gone, or this one corrected with other settings, is dropped)
    cache.mix.retain(|(_, input, output)| output.strong_count() > 0 && input.upgrade().is_some_and(|x| !Arc::ptr_eq(&x, src)));
    if cache.mix.len() >= MIXES {
        cache.mix.remove(0);
    }
    cache.mix.push((r.clone(), Arc::downgrade(src), Arc::downgrade(&image)));
    cache.last = Some(image.clone());
    Ok(image)
}

/// How one render corrects its pixels: the settings, their Amount as a fraction, the sky's protection and the size.
struct Correct<'a> {
    r: &'a Reflection,
    amount: f32,
    sky: Option<&'a lightcraft_raster::Plane>,
    width: usize,
    height: usize,
}

impl Correct<'_> {
    /// The correction of pixel `i` by `delta`.
    fn pixel(&self, pixel: &mut [f32; 3], delta: &[f32; 3], i: usize) {
        // no change here (a tile's margin): the pixel stays exactly as it was, negative values included
        if delta.iter().all(|d| *d == 0.0) {
            return;
        }
        let (r, w, h) = (self.r, self.width as f64, self.height as f64);
        let x = (i % self.width.max(1)) as f64 + 0.5;
        let y = (i / self.width.max(1)) as f64 + 0.5;
        if r.limit_region && (x * 100.0 / w < r.left || x * 100.0 / w > r.right || y * 100.0 / h < r.top || y * 100.0 / h > r.bottom) {
            return;
        }
        let mut a = self.amount * (1.0 - self.sky.and_then(|s| s.data.get(i)).copied().unwrap_or(0.0).clamp(0.0, 1.0));
        if r.detail_protection > 0.0 {
            let brightness = pixel.iter().copied().fold(0.0f32, f32::max);
            let largest = delta.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
            let cap = brightness * (1.0 - r.detail_protection as f32 / 100.0);
            if largest > cap && largest > 0.0 {
                a *= cap / largest;
            }
        }
        if a <= 0.0 {
            return;
        }
        for (v, d) in pixel.iter_mut().zip(delta) {
            *v = (*v - a * d).max(0.0);
        }
    }
}

/// Models live under the platform's application support directory, or an explicit override.
pub fn models_dir() -> Option<std::path::PathBuf> {
    // Fork feature (fork/reflection-removal.md): the folder shared with PhotoCraft comes first.
    shared_models::models_dir(
        std::env::var_os("LIGHTCRAFT_REFLECTION_MODELS"),
        crate::shared_models::default_shared_models_dir(),
        crate::config::config_dir(),
    )
}
pub fn valid_model(model: &str) -> bool {
    matches!(model, "dsrnet-s" | "dsrnet-l" | "dsrnet-l-nature" | "dirs-mugi" | "dirs-pair" | "rdnet")
}
#[cfg(not(target_arch = "wasm32"))]
pub fn available_model(model: &str) -> bool {
    valid_model(model) && models_dir().is_some_and(|p| lightcraft_reflections::installed_model(&p.join(model), model))
}
#[cfg(target_arch = "wasm32")]
pub fn available_model(_model: &str) -> bool {
    false
}
pub fn available() -> bool {
    ["dirs-mugi", "dirs-pair", "rdnet", "dsrnet-s", "dsrnet-l-nature", "dsrnet-l"].iter().any(|m| available_model(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn make(source: crate::media::SourceRef, key: Option<Hash128>, edge: u32, model: &str) -> Result<Reflection, String> {
    use std::io::{BufWriter, Write};
    if !matches!(edge, 384 | 768 | 1024) || !valid_model(model) {
        return Err("Invalid reflection model or quality".into());
    }
    let dir = models_dir().ok_or("No reflection model directory")?.join(model);
    let net = lightcraft_reflections::Runner::load(&dir, model, false)?;
    let src = source.load()?;
    let small = lightcraft_raster::resample::fit(&src, edge as usize, edge as usize, lightcraft_raster::resample::Filter::Lanczos3);
    let matrix = lightcraft_color::REC2020.to_space(&lightcraft_color::SRGB);
    let bytes: Vec<u8> = small.data.iter().flat_map(|p| matrix.apply_f32(*p).map(lightcraft_color::transfer::encode_srgb8)).collect();
    let clean = net.infer(&bytes, small.width, small.height)?;
    // Fork (fork/glare-highlights.md): the folder tests can replace
    let root = area::cache_root()?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    let path = root.join(format!("{}-{nonce}.lcr", std::process::id()));
    let file = std::fs::OpenOptions::new().create_new(true).write(true).open(&path).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut f = BufWriter::new(file);
        f.write_all(MAGIC)
            .and_then(|_| f.write_all(&(small.width as u32).to_le_bytes()))
            .and_then(|_| f.write_all(&(small.height as u32).to_le_bytes()))
            .map_err(|e| e.to_string())?;
        let to_working = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
        for (a, b) in bytes.as_chunks::<3>().0.iter().zip(clean) {
            let a = *a;
            let a = to_working.apply_f32(a.map(lightcraft_color::transfer::decode_srgb8));
            let b = to_working.apply_f32(b.map(lightcraft_color::transfer::srgb_to_linear));
            for (a, b) in a.iter().zip(b) {
                f.write_all(&(a - b).to_le_bytes()).map_err(|e| e.to_string())?;
            }
        }
        f.flush().map_err(|e| e.to_string())?;
        f.get_ref().sync_all().map_err(|e| e.to_string())?;
        Ok(Reflection {
            enabled: true,
            correction: path.to_string_lossy().into(),
            source_key: identity(key),
            // Fork (fork/glare-highlights.md): the full result; at 35 % with Detail Protection 60 % only about a fifth
            // of the model's change showed, which read as "does nothing"
            amount: 100.0,
            quality: edge,
            model: model.into(),
            protect_sky: true,
            detail_protection: 60.0,
            ..Default::default()
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    result
}

#[cfg(not(target_arch = "wasm32"))]
pub fn install_check(path: &std::path::Path) -> Result<(String, Vec<u8>), String> {
    let (manifest, bytes) = lightcraft_reflections::verified_weights(path)?;
    Ok((manifest.architecture, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn grid(path: &std::path::Path, value: f32) {
        let mut b = MAGIC.to_vec();
        b.extend(1u32.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        for _ in 0..3 {
            b.extend(value.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }
    #[test]
    fn reflection_is_source_bound_zero_is_exact_and_strength_is_linear() {
        let path = std::env::temp_dir().join(format!("lc-reflection-grid-{}", std::process::id()));
        grid(&path, 0.2);
        let key = Some(Hash128(123));
        let mut r = Reflection {
            enabled: true,
            correction: path.to_string_lossy().into(),
            source_key: identity(key),
            amount: 50.0,
            quality: 384,
            ..Default::default()
        };
        let src = Arc::new(Rgb32f::filled(2, 2, [0.5, 0.5, 2.0]));
        let out = apply(&src, &r, key, None).unwrap();
        assert!((out.data[0][0] - 0.4).abs() < 1e-5);
        assert!((out.data[0][2] - 1.9).abs() < 1e-5);
        assert!(Arc::ptr_eq(&out, &apply(&src, &r, key, None).unwrap()));
        assert!(apply(&src, &r, Some(Hash128(456)), None).is_err());
        r.amount = 0.0;
        assert!(Arc::ptr_eq(&src, &apply(&src, &r, key, None).unwrap()));
        std::fs::remove_file(path).unwrap();
    }
    /// Issue #373: a thumbnail corrected between two loupe renders leaves the loupe's corrected picture as it was, so
    /// the view's kept stages (keyed by that picture) still serve its next render.
    #[test]
    fn a_thumbnail_between_two_loupe_renders_keeps_the_loupes_corrected_picture() {
        let path = std::env::temp_dir().join(format!("lc-reflection-mixes-{}", std::process::id()));
        grid(&path, 0.2);
        let key = Some(Hash128(321));
        let mut r =
            Reflection { enabled: true, correction: path.to_string_lossy().into(), source_key: identity(key), amount: 50.0, ..Default::default() };
        let loupe = Arc::new(Rgb32f::filled(4, 4, [0.5, 0.5, 0.5]));
        let thumb = Arc::new(Rgb32f::filled(2, 2, [0.5, 0.5, 0.5]));
        let first = apply(&loupe, &r, key, None).unwrap();
        let small = apply(&thumb, &r, key, None).unwrap();
        assert_eq!(small.width, 2);
        assert!(Arc::ptr_eq(&first, &apply(&loupe, &r, key, None).unwrap()), "the loupe's picture is the one corrected before");
        // (other settings: corrected again, never the old picture)
        r.amount = 100.0;
        let stronger = apply(&loupe, &r, key, None).unwrap();
        assert!(!Arc::ptr_eq(&first, &stronger));
        assert!(stronger.data[0][0] < first.data[0][0]);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn reflection_survives_settings_roundtrip_and_affects_view_and_export() {
        let mut session = crate::Session::with_demo();
        let id = session.active().unwrap();
        let plain = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        let job = session.render_job(id, 128, 128, false, true).unwrap();
        let path = std::env::temp_dir().join(format!("lc-reflection-render-{}", std::process::id()));
        grid(&path, 0.15);
        let mut d = (*session.develop_of(id).unwrap()).clone();
        d.reflection = Reflection {
            enabled: true,
            correction: path.to_string_lossy().into(),
            source_key: identity(job.source_key),
            amount: 100.0,
            quality: 384,
            ..Default::default()
        };
        let json = serde_json::to_vec(&d).unwrap();
        let restored = serde_json::from_slice(&json).unwrap();
        session.set_develop(id, restored, "Reflections").unwrap();
        let view = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        assert_ne!(plain.data, view.data);
        let export = session
            .export_job(id, view.width, view.height, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8)
            .unwrap()
            .run()
            .rendered
            .unwrap()
            .image;
        // (an export shrinks with a sharper filter than a view, #2970: the view it is compared with is made with it too)
        let mut sharp = session.render_job(id, 128, 128, false, true).unwrap();
        sharp.request.downscale = lightcraft_pipeline::Downscale::Sharp;
        sharp.cache = None;
        sharp.view_cache = None;
        assert_eq!(sharp.run().rendered.unwrap().image, export);
        session.execute("develop.set", &serde_json::json!({"control":"reflection.amount","value":0})).unwrap();
        let zero = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        assert_eq!(plain, zero);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn region_and_detail_protection_preserve_clouds_and_cache_keys() {
        let path = std::env::temp_dir().join(format!("lc-reflection-protection-{}", std::process::id()));
        grid(&path, 1.0);
        let key = Some(Hash128(888));
        let src = Arc::new(Rgb32f::filled(4, 4, [0.8, 0.9, 1.0]));
        let mut r = Reflection {
            enabled: true,
            correction: path.to_string_lossy().into(),
            source_key: identity(key),
            amount: 100.0,
            quality: 384,
            ..Default::default()
        };
        let unprotected = apply(&src, &r, key, None).unwrap();
        assert_eq!(unprotected.data[0], [0.0, 0.0, 0.0]);
        r.detail_protection = 80.0;
        let gentle = apply(&src, &r, key, None).unwrap();
        assert!(gentle.data[0][0] > 0.59, "clouds must not disappear");
        r.limit_region = true;
        r.top = 50.0;
        let limited = apply(&src, &r, key, None).unwrap();
        assert_eq!(&limited.data[..8], &src.data[..8]);
        assert_ne!(&limited.data[8..], &src.data[8..]);
        r.detail_protection = 100.0;
        assert_eq!(*apply(&src, &r, key, None).unwrap(), *src);
        let small = Arc::new(lightcraft_raster::resample::resize(&src, 2, 2, lightcraft_raster::resample::Filter::Bilinear));
        r.detail_protection = 80.0;
        let scaled = apply(&small, &r, key, None).unwrap();
        assert_eq!(&scaled.data[..2], &small.data[..2]);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn default_settings_stay_compatible_and_area_controls_do_not_cross() {
        let mut d = lightcraft_develop::DevelopSettings::default();
        let json = serde_json::to_value(&d).unwrap();
        assert!(json.get("reflection").is_none());
        assert!(lightcraft_develop::controls::set(&mut d, "reflection.left", 100.0));
        assert!(d.reflection.left < d.reflection.right);
        assert!(lightcraft_develop::controls::set(&mut d, "reflection.bottom", 0.0));
        assert!(d.reflection.top < d.reflection.bottom);
    }
    #[test]
    fn a_tile_with_no_change_leaves_its_pixels_exactly_as_they_were() {
        // negative linear values (outside the gamut) under a tile's zero margin must not be clamped to 0
        let dir = std::env::temp_dir().join(format!("lc-reflection-zero-{}", std::process::id()));
        let mut grid = Rgb32f::filled(4, 4, [0.0; 3]);
        grid.data[5] = [0.1, 0.1, 0.1];
        let tile = tiles::Tile { rect: [0.0, 0.0, 1.0, 1.0], grid };
        let key = Some(Hash128(4321));
        let r = area::save_in(&dir, &[tile], key, Reflection { amount: 100.0, ..Default::default() }).unwrap();
        let src = Arc::new(Rgb32f::filled(8, 8, [-0.05, 0.5, -0.01]));
        let out = apply(&src, &r, key, None).unwrap();
        assert_eq!(out.data[0], src.data[0]);
        assert_eq!(out.data[63], src.data[63]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_reflection_file_is_an_error_not_a_panic() {
        let path = std::env::temp_dir().join(format!("lc-reflection-corrupt-{}", std::process::id()));
        std::fs::write(&path, b"LCREFL01").unwrap();
        assert!(tiles::read(&path.to_string_lossy()).is_err());
        grid(&path, f32::NAN);
        assert!(tiles::read(&path.to_string_lossy()).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
