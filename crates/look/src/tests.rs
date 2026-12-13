use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;
use lightcraft_scenes::{Kind, render_srgb_linear};

use super::reference::{self, Source};
use super::*;

/// A procedural photo in the working space (linear Rec.2020), as an imported JPEG's source.
fn scene(kind: Kind, seed: u32) -> Rgb32f {
    let m = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020).to_f32();
    render_srgb_linear(kind, seed, 300, 200).map(|p| {
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
        ]
    })
}

fn fit(src: &Rgb32f, settings: &DevelopSettings, reference: &Rgba8) -> MatchResult {
    let info = SourceInfo::default();
    let never = AtomicBool::new(false);
    match_look(&Target { src, info: &info, settings }, reference, &[RegionPair::whole()], &MatchOptions::default(), &never, &|_, _| {}).unwrap()
}

fn render(src: &Rgb32f, d: &DevelopSettings) -> Rgba8 {
    render_reference(src, &SourceInfo::default(), d, 256)
}

fn value(r: &MatchResult, id: &str) -> f64 {
    if id == "wb.temp" {
        return r.settings.wb.temp;
    }
    controls::get(&r.settings, id).unwrap_or(f64::NAN)
}

fn edited(f: impl FnOnce(&mut DevelopSettings)) -> DevelopSettings {
    let mut d = DevelopSettings::default();
    f(&mut d);
    d
}

#[test]
fn matching_a_photo_to_itself_changes_nothing() {
    let src = scene(Kind::AlpineLake, 11);
    let d = edited(|d| {
        d.light.exposure = 0.3;
        d.light.contrast = 15.0;
        d.color.vibrance = 10.0;
    });
    let r = fit(&src, &d, &render(&src, &d));
    eprintln!("{:#?} loss {} → {}", r.changes, r.loss_before, r.loss_after);
    for c in &r.changes {
        let tol = match c.id.as_str() {
            "light.exposure" => 0.05,
            "wb.temp" => 100.0,
            _ => 3.0,
        };
        assert!((c.to - c.from).abs() <= tol, "{} moved {} → {}", c.id, c.from, c.to);
    }
    assert!(r.curve.is_none(), "no curve for the same look: {:?}", r.curve);
    assert!(r.loss_after <= r.loss_before);
}

#[test]
fn recovers_known_slider_changes() {
    let src = scene(Kind::Canyon, 17);
    let a = DevelopSettings::default();
    let b = edited(|d| {
        d.wb.mode = lightcraft_develop::WbMode::Custom;
        d.wb.temp = 7600.0;
        d.light.exposure = 0.5;
        d.color.saturation = 20.0;
    });
    let r = fit(&src, &a, &render(&src, &b));
    eprintln!("{:#?} loss {} → {}", r.changes, r.loss_before, r.loss_after);
    assert!((value(&r, "wb.temp") - 7600.0).abs() < 400.0, "temp {}", value(&r, "wb.temp"));
    assert!((value(&r, "light.exposure") - 0.5).abs() < 0.2, "exposure {}", value(&r, "light.exposure"));
    let colour = value(&r, "color.saturation") + 0.5 * value(&r, "color.vibrance");
    assert!((colour - 20.0).abs() < 10.0, "saturation {colour}");
    assert!(r.loss_after < r.loss_before * 0.1, "loss {} → {}", r.loss_before, r.loss_after);
}

#[test]
fn a_warmer_reference_raises_temp() {
    let target = scene(Kind::AlpineLake, 41);
    // another photo of the same kind of scene (a reference is usually picked for being alike)
    let other = scene(Kind::AlpineLake, 11);
    let neutral = fit(&target, &DevelopSettings::default(), &render(&other, &DevelopSettings::default()));
    let warm_ref = edited(|d| {
        d.wb.mode = lightcraft_develop::WbMode::Custom;
        d.wb.temp = 9000.0;
    });
    let warm = fit(&target, &DevelopSettings::default(), &render(&other, &warm_ref));
    assert!(value(&warm, "wb.temp") > value(&neutral, "wb.temp") + 300.0, "warm {} neutral {}", value(&warm, "wb.temp"), value(&neutral, "wb.temp"));
    assert!(value(&warm, "wb.temp") > 6500.0);
}

#[test]
fn a_darker_reference_lowers_exposure() {
    let target = scene(Kind::Beach, 19);
    let other = scene(Kind::Dunes, 7);
    let dark = fit(&target, &DevelopSettings::default(), &render(&other, &edited(|d| d.light.exposure = -1.2)));
    let plain = fit(&target, &DevelopSettings::default(), &render(&other, &DevelopSettings::default()));
    assert!(
        value(&dark, "light.exposure") < value(&plain, "light.exposure") - 0.3,
        "dark {} plain {}",
        value(&dark, "light.exposure"),
        value(&plain, "light.exposure")
    );
    assert!(value(&dark, "light.exposure") < 0.0);
}

#[test]
fn cancelling_stops_the_match() {
    let src = scene(Kind::Lavender, 9);
    let reference = render(&src, &edited(|d| d.light.exposure = 1.0));
    let cancel = AtomicBool::new(false);
    let info = SourceInfo::default();
    let d = DevelopSettings::default();
    let r = match_look(
        &Target { src: &src, info: &info, settings: &d },
        &reference,
        &[RegionPair::whole()],
        &MatchOptions::default(),
        &cancel,
        &|n, _| {
            if n >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    );
    assert_eq!(r.unwrap_err(), LookError::Cancelled);
}

#[test]
fn applying_writes_only_the_moved_sliders() {
    let src = scene(Kind::Canyon, 17);
    let r = fit(&src, &DevelopSettings::default(), &render(&src, &edited(|d| d.light.exposure = 0.8)));
    // the photo moved on meanwhile: its other sliders stay
    let mut now = edited(|d| d.effects.clarity = 40.0);
    r.apply_to(&mut now, &SourceInfo::default());
    assert_eq!(now.effects.clarity, 40.0);
    assert!((now.light.exposure - value(&r, "light.exposure")).abs() < 1e-9);
}

#[test]
fn empty_inputs_are_errors() {
    let src = scene(Kind::Canyon, 17);
    let info = SourceInfo::default();
    let d = DevelopSettings::default();
    let never = AtomicBool::new(false);
    let t = Target { src: &src, info: &info, settings: &d };
    let empty = Rgba8::new(0, 0);
    assert!(matches!(match_look(&t, &empty, &[RegionPair::whole()], &MatchOptions::default(), &never, &|_, _| {}), Err(LookError::Invalid(_))));
    let one = Rgba8::filled(4, 4, [128, 128, 128, 255]);
    assert!(matches!(match_look(&t, &one, &[], &MatchOptions::default(), &never, &|_, _| {}), Err(LookError::Invalid(_))));
    let blank = RegionPair { reference: Some(lightcraft_raster::Plane::filled(4, 4, 0.0)), ..RegionPair::whole() };
    assert!(matches!(match_look(&t, &one, &[blank], &MatchOptions::default(), &never, &|_, _| {}), Err(LookError::Invalid(_))));
    let nopixels = Rgb32f::new(0, 0);
    let t0 = Target { src: &nopixels, info: &info, settings: &d };
    assert!(matches!(match_look(&t0, &one, &[RegionPair::whole()], &MatchOptions::default(), &never, &|_, _| {}), Err(LookError::Invalid(_))));
}

#[test]
fn bad_web_addresses_are_errors() {
    let never = AtomicBool::new(false);
    for url in ["http://example.com/a.jpg", "ftp://example.com/a.jpg", "not an address", "https://", "https://user:pw@example.com/a.jpg", ""] {
        let r = reference::load(&Source::Url(url.into()), None, &never);
        assert!(matches!(r, Err(LookError::Download(_))), "{url}: {r:?}");
    }
}

fn later() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(3600)
}

#[test]
fn a_download_past_its_deadline_stops() {
    // a server that never stops sending a trickle
    let gone = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1)).unwrap();
    let r = reference::read_capped(None, reference::MAX_BYTES, gone, |buf| Ok(buf.len().min(10)));
    assert!(matches!(r, Err(LookError::Download(_))), "{r:?}");
}

#[test]
fn an_image_too_large_to_decode_is_refused_from_its_header() {
    // a PNG header that says 12000×12000 (144 MP, 1.6 GB as float RGB) and little else
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend(12_000u32.to_be_bytes());
    ihdr.extend(12_000u32.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    png.extend(13u32.to_be_bytes());
    png.extend(&ihdr);
    png.extend(crc32(&ihdr).to_be_bytes());
    for (kind, data) in [(&b"IDAT"[..], &[0x78u8, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01][..]), (&b"IEND"[..], &[][..])] {
        let mut chunk = kind.to_vec();
        chunk.extend(data);
        png.extend((data.len() as u32).to_be_bytes());
        png.extend(&chunk);
        png.extend(crc32(&chunk).to_be_bytes());
    }
    assert!(lightcraft_codecs::read_header(&png).is_ok_and(|h| h.width == 12_000), "the header reads");
    let r = reference::decode(&png);
    assert!(matches!(r, Err(LookError::TooLarge(_))), "{r:?}");
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

#[test]
fn a_damaged_cached_download_is_removed_not_returned() {
    let dir = std::env::temp_dir().join(format!("lightcraft-look-badcache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = "https://example.invalid/damaged.jpg";
    let cached = dir.join(reference::cache_name(url));
    std::fs::write(&cached, b"not an image").unwrap();
    let never = AtomicBool::new(false);
    // the cached file is dropped and the address tried again (it does not exist)
    let r = reference::load(&Source::Url(url.into()), Some(&dir), &never);
    assert!(matches!(r, Err(LookError::Download(_))), "{r:?}");
    assert!(!cached.exists(), "the damaged file is removed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_huge_download_is_refused() {
    // announced larger than the cap: refused before reading
    let mut reads = 0;
    let r = reference::read_capped(Some(reference::MAX_BYTES + 1), reference::MAX_BYTES, later(), |_| {
        reads += 1;
        Ok(0)
    });
    assert!(matches!(r, Err(LookError::TooLarge(_))));
    assert_eq!(reads, 0);
    // no length announced, more sent than the cap: refused once past it
    let mut sent = 0u64;
    let r = reference::read_capped(None, 1 << 20, later(), |buf| {
        sent += buf.len() as u64;
        buf.fill(0);
        Ok(buf.len())
    });
    assert!(matches!(r, Err(LookError::TooLarge(_))));
    assert!(sent <= (1 << 20) + 64 * 1024);
    // within the cap: all of it
    let mut left = 100_000usize;
    let r = reference::read_capped(Some(100_000), reference::MAX_BYTES, later(), |buf| {
        let n = left.min(buf.len());
        left -= n;
        Ok(n)
    });
    assert_eq!(r.map(|b| b.len()), Ok(100_000));
}

#[test]
fn corrupt_or_missing_images_are_errors() {
    let never = AtomicBool::new(false);
    assert!(matches!(reference::load(&Source::Bytes(b"not an image at all".to_vec()), None, &never), Err(LookError::Decode(_))));
    assert!(matches!(reference::load(&Source::Bytes(Vec::new()), None, &never), Err(LookError::Decode(_))));
    // a real JPEG cut short, and one with its data scrambled
    let img = Rgba8::from_fn(64, 48, |x, y| [(x * 4) as u8, (y * 5) as u8, 90, 255]);
    let jpeg = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap();
    assert!(reference::decode(&jpeg).is_ok());
    // half a JPEG may still decode (the rest grey): never a panic; with no image data left, an error
    let _ = reference::load(&Source::Bytes(jpeg[..jpeg.len() / 2].to_vec()), None, &never);
    for cut in [40, 3] {
        assert!(reference::load(&Source::Bytes(jpeg[..cut].to_vec()), None, &never).is_err(), "cut at {cut}");
    }
    let mut scrambled = jpeg.clone();
    for (i, b) in scrambled.iter_mut().enumerate().skip(200) {
        *b = b.wrapping_mul(31).wrapping_add(i as u8);
    }
    let _ = reference::load(&Source::Bytes(scrambled), None, &never);
    assert!(matches!(reference::load(&Source::File("/no/such/reference.jpg".into()), None, &never), Err(LookError::Io(_))));
}

#[test]
fn a_downloaded_reference_is_read_from_the_cache() {
    let dir = std::env::temp_dir().join(format!("lightcraft-look-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = Rgba8::from_fn(32, 32, |x, _| [(x * 8) as u8, 120, 60, 255]);
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    let url = "https://example.invalid/reference.png";
    std::fs::write(dir.join(reference::cache_name(url)), &png).unwrap();
    let never = AtomicBool::new(false);
    let got = reference::load(&Source::Url(url.into()), Some(&dir), &never).unwrap();
    assert_eq!((got.width, got.height), (32, 32));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn amount_scales_the_changes() {
    let src = scene(Kind::Canyon, 17);
    let r = fit(&src, &DevelopSettings::default(), &render(&src, &edited(|d| d.light.exposure = 0.8)));
    let half = r.scaled(0.5);
    let ex = |r: &MatchResult| r.changes.iter().find(|c| c.id == "light.exposure").map(|c| c.to).unwrap();
    assert!((ex(&half) - ex(&r) / 2.0).abs() < 1e-9);
    assert_eq!(r.scaled(f64::NAN).changes, r.changes);
}

#[test]
fn amount_zero_leaves_the_settings_exactly_as_they_were() {
    // a match that moves white balance, the grading wheels (hue and saturation) and the curve
    let src = scene(Kind::AlpineLake, 41);
    let reference = render(&scene(Kind::OceanSunset, 3), &DevelopSettings::default());
    let r = fit(&src, &DevelopSettings::default(), &reference);
    assert!(r.changes.iter().any(|c| c.id.starts_with("wb.")) && r.changes.iter().any(|c| c.id.ends_with(".hue")), "{:?}", r.changes);
    let none = r.scaled(0.0);
    assert!(none.changes.is_empty(), "{:?}", none.changes);
    assert!(none.curve.is_none());
    let before = DevelopSettings::default();
    let mut after = before.clone();
    none.apply_to(&mut after, &SourceInfo::default());
    assert_eq!(serde_json::to_string(&after).unwrap(), serde_json::to_string(&before).unwrap());
}

#[test]
fn a_grading_hue_scales_along_the_shorter_arc() {
    let r = MatchResult {
        settings: DevelopSettings::default(),
        changes: vec![
            Change { id: "grading.shadows.hue".into(), from: 350.0, to: 30.0 },
            Change { id: "grading.shadows.sat".into(), from: 20.0, to: 40.0 },
        ],
        curve: None,
        look: None,
        look_from: Default::default(),
        loss_before: 0.0,
        loss_after: 0.0,
        evals: 0,
    };
    let half = r.scaled(0.5);
    let hue = half.changes.iter().find(|c| c.id == "grading.shadows.hue").unwrap().to;
    assert!((hue - 10.0).abs() < 1e-9, "350° → 30° halfway is 10°, not 190°: {hue}");
}

/// A grey wall (working space, linear) with a small muted yellow patch on it.
fn grey_photo() -> Rgb32f {
    Rgb32f::from_fn(240, 160, |x, y| {
        let v = 0.04 + 0.7 * (x as f32 / 240.0) * (0.6 + 0.4 * y as f32 / 160.0);
        if (100..140).contains(&x) && (60..110).contains(&y) { [0.42, 0.36, 0.12] } else { [v, v, v] }
    })
}

#[test]
fn white_balance_follows_the_neutrals_not_a_big_coloured_object() {
    // the reference: a cool grey wall, and a large saturated yellow shirt covering half of it
    let reference = Rgba8::from_fn(240, 160, |x, y| {
        let g = (60.0 + 150.0 * x as f32 / 240.0) as u8;
        if (60..180).contains(&x) && y > 20 { [235, 205, 25, 255] } else { [g.saturating_sub(10), g.saturating_sub(2), g.saturating_add(14), 255] }
    });
    let r = fit(&grey_photo(), &DevelopSettings::default(), &reference);
    assert!(value(&r, "wb.temp") < 6500.0, "cooler like the reference's wall, not warmer like its shirt: {}", value(&r, "wb.temp"));
}

#[test]
fn pictures_past_the_pixel_cap_are_refused_and_large_ones_made_small() {
    assert!(matches!(reference::check_pixels(20_000, 20_000), Err(LookError::TooLarge(_))));
    assert!(matches!(reference::check_pixels(usize::MAX, 2), Err(LookError::TooLarge(_))));
    assert!(reference::check_pixels(8000, 6000).is_ok());
    let big = Rgba8::from_fn(3000, 1000, |x, _| [(x % 256) as u8, 128, 64, 255]);
    let small = reference::fit_edge(&big, reference::EDGE).unwrap();
    assert_eq!((small.width, small.height), (1024, 341));
    // a picture already small is kept as it is
    let little = Rgba8::from_fn(300, 200, |x, _| [x as u8, 0, 0, 255]);
    assert_eq!(reference::fit_edge(&little, reference::EDGE).unwrap().data, little.data);
}

fn fit_with(src: &Rgb32f, settings: &DevelopSettings, reference: &Rgba8, opts: &MatchOptions) -> MatchResult {
    let info = SourceInfo::default();
    let never = AtomicBool::new(false);
    match_look(&Target { src, info: &info, settings }, reference, &[RegionPair::whole()], opts, &never, &|_, _| {}).unwrap()
}

/// The furthest a change to `id` may go (the fit's caps, plus rounding).
fn cap_of(c: &Change) -> f64 {
    use params::{Param, Zone};
    let id = c.id.as_str();
    let p = match id {
        "wb.temp" => return f64::INFINITY,
        "wb.tint" => Param::Tint,
        _ if id.starts_with("grading.") && id.ends_with(".hue") => return f64::INFINITY,
        _ if id.starts_with("grading.") => Param::Wheel(Zone::Shadows, false),
        _ => Param::Control(lightcraft_develop::CONTROLS.iter().find(|s| s.id == id).map(|s| s.id).unwrap()),
    };
    p.cap(true) + 0.51
}

#[test]
fn the_fit_never_moves_a_slider_past_its_cap() {
    let src = scene(Kind::Canyon, 17);
    // a reference far away in every way: the fit would push sliders to their ends without the caps
    let wild = edited(|d| {
        d.light.contrast = 100.0;
        d.light.shadows = -100.0;
        d.color.saturation = 100.0;
        d.color.vibrance = 100.0;
        controls::set(d, "mixer.blue.lum", -100.0);
        controls::set(d, "mixer.orange.sat", 100.0);
        d.wb.mode = lightcraft_develop::WbMode::Custom;
        d.wb.temp = 3000.0;
    });
    let r = fit(&src, &DevelopSettings::default(), &render(&scene(Kind::AlpineLake, 5), &wild));
    eprintln!("{:#?}", r.changes);
    for c in &r.changes {
        assert!((c.to - c.from).abs() <= cap_of(c), "{} moved {} → {}", c.id, c.from, c.to);
        if let Some(spec) = lightcraft_develop::CONTROLS.iter().find(|s| s.id == c.id && !c.id.starts_with("grading.") && c.id != "wb.temp") {
            let (lo, hi) = params::Param::Control(spec.id).band();
            assert!(c.to >= lo - 0.51 && c.to <= hi + 0.51, "{} at {} is outside {lo}..{hi}", c.id, c.to);
        }
        if c.id.starts_with("mixer.") {
            assert!((c.to - c.from).abs() <= 35.5, "{} moved {} → {}", c.id, c.from, c.to);
        }
    }
    let mired = |t: f64| 1e6 / t;
    assert!((mired(value(&r, "wb.temp")) - mired(DevelopSettings::default().wb.temp)).abs() <= 81.0);
}

#[test]
fn a_near_identical_pair_moves_little() {
    let src = scene(Kind::AlpineLake, 3);
    let d = DevelopSettings::default();
    let near = edited(|d| {
        d.light.exposure = 0.05;
        d.color.saturation = 3.0;
    });
    let r = fit(&src, &d, &render(&src, &near));
    eprintln!("{:#?}", r.changes);
    for c in &r.changes {
        let tol = match c.id.as_str() {
            "light.exposure" => 0.2,
            "wb.temp" => 250.0,
            _ => 8.0,
        };
        assert!((c.to - c.from).abs() <= tol, "{} moved {} → {}", c.id, c.from, c.to);
    }
}

#[test]
fn the_residual_look_is_off_by_default_and_empty_for_the_same_look() {
    let src = scene(Kind::AlpineLake, 11);
    let d = edited(|d| d.light.exposure = 0.2);
    let reference = render(&src, &d);
    assert!(fit(&src, &d, &reference).look.is_none(), "off by default");
    let on = MatchOptions { look: true, ..MatchOptions::default() };
    let r = fit_with(&src, &d, &reference, &on);
    assert!(r.look.is_none() && r.settings.look.is_identity(), "{:?}", r.look);
}

#[test]
fn the_residual_look_carries_a_cast_the_sliders_leave() {
    let src = scene(Kind::Canyon, 17);
    // a look no slider makes: a green cast in the highlights only, and redder, bluer shadows
    let look = lightcraft_develop::ResidualLook { cast: [[0.03, -0.03], [0.0, 0.0], [-0.03, 0.03]], ..Default::default() };
    let reference = render(&src, &edited(|d| d.look = look.clone()));
    let off = MatchOptions { grading: false, ..MatchOptions::default() };
    let without = fit_with(&src, &DevelopSettings::default(), &reference, &off);
    let with = fit_with(&src, &DevelopSettings::default(), &reference, &MatchOptions { look: true, ..off });
    eprintln!("look {:?} loss {} vs {}", with.look, with.loss_after, without.loss_after);
    let fitted = with.look.as_ref().expect("a Look");
    assert!(with.loss_after < without.loss_after);
    assert_eq!(with.settings.look, *fitted);
    // its Amount scales with Match Look's, and Amount 0 leaves no Look
    assert_eq!(with.scaled(0.5).look.map(|l| l.amount), Some(50.0));
    assert!(with.scaled(0.0).look.is_none());
}

#[test]
fn a_match_keeps_the_photos_look_unless_it_fits_a_new_one() {
    let src = scene(Kind::AlpineLake, 11);
    let mut d = DevelopSettings::default();
    d.look.cast[1] = [0.02, 0.02];
    let reference = render(&src, &DevelopSettings::default());
    let kept = fit(&src, &d, &reference);
    assert!(kept.look.is_none() && kept.settings.look == d.look, "unticked keeps the Look: {:?}", kept.settings.look);
    let on = MatchOptions { look: true, ..MatchOptions::default() };
    let r = fit_with(&src, &d, &reference, &on);
    assert!(r.settings.look.is_identity(), "a new fit replaces it: {:?}", r.settings.look);
}

#[test]
fn a_small_amount_stays_close_to_the_photos_earlier_look() {
    let mut from = lightcraft_develop::ResidualLook::default();
    from.cast[1] = [0.02, 0.0];
    let mut to = lightcraft_develop::ResidualLook::default();
    to.cast[1] = [0.0, 0.03];
    let r = MatchResult {
        settings: DevelopSettings::default(),
        changes: Vec::new(),
        curve: None,
        look: Some(to.clone()),
        look_from: from.clone(),
        loss_before: 0.0,
        loss_after: 0.0,
        evals: 0,
    };
    let one = r.scaled(0.01).look.unwrap();
    assert!((one.cast[1][0] - 0.0198).abs() < 1e-6 && (one.cast[1][1] - 0.0003).abs() < 1e-6 && one.amount == 100.0, "{one:?}");
    assert_eq!(r.scaled(1.0).look, Some(to));
    assert!(r.scaled(0.0).look.is_none(), "Amount 0 leaves the Look as it was");
}

/// Caps bound the final value too: a photo already at Saturation 40 matched to a far more colourful reference
/// stops at the band's 50, not 40 + 35.
#[test]
fn the_fit_keeps_each_slider_within_its_band() {
    let src = scene(Kind::Canyon, 17);
    let start = edited(|d| d.color.saturation = 40.0);
    let reference = render(&src, &edited(|d| d.color.saturation = 100.0));
    let r = fit(&src, &start, &reference);
    let sat = value(&r, "color.saturation");
    assert!(sat <= 50.5, "saturation {sat}");
    // a photo already past the band is not pulled in, only kept from going further
    let past = edited(|d| d.color.saturation = 70.0);
    let r = fit(&src, &past, &reference);
    assert!(value(&r, "color.saturation") <= 70.5, "saturation {}", value(&r, "color.saturation"));
}

/// The residual Look has renders of its own: a budget the sliders use up still leaves it room.
#[test]
fn the_look_runs_when_the_sliders_use_their_renders() {
    let src = scene(Kind::Canyon, 17);
    let look = lightcraft_develop::ResidualLook { cast: [[0.0, -0.03], [0.0, 0.0], [-0.03, 0.0]], ..Default::default() };
    let reference = render(&src, &edited(|d| d.look = look.clone()));
    let opts = MatchOptions { budget: 60, look: true, grading: false, ..MatchOptions::default() };
    let r = fit_with(&src, &DevelopSettings::default(), &reference, &opts);
    assert!(r.look.is_some(), "a Look within {} renders", r.evals);
}

/// A grading wheel from a damaged file (an infinite hue) is no panic: the fit leaves that wheel alone.
#[test]
fn non_finite_settings_are_no_panic() {
    let src = scene(Kind::AlpineLake, 3);
    let mut d = DevelopSettings::default();
    d.grading.shadows.hue = f64::INFINITY;
    d.grading.shadows.sat = 20.0;
    d.grading.highlights.sat = f64::NAN;
    let r = fit(&src, &d, &render(&src, &edited(|d| d.light.exposure = 0.5)));
    assert!(r.loss_after.is_finite() || r.loss_after == f64::MAX);
}
