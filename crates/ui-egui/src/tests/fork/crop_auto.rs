//! The Crop panel's automatic steps keep the ratio and the lock the tool shows (#568).

use std::time::Duration;

use serde_json::json;

use crate::headless::{HANG, Headless};
use crate::tests_fixtures::SyntheticLibrary;

const T: Duration = Duration::from_secs(60);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

/// Two photos of `size` with a horizon 3° off level, the crop tool open on the second one, which has no crop yet and so
/// shows the ratio chosen on the first.
fn untouched_photo_with(aspect: &serde_json::Value, size: [usize; 2]) -> (SyntheticLibrary, Headless) {
    let lib = SyntheticLibrary::with_pictures("crop-auto", 2, size, |x, y| {
        let horizon = size[1] as f64 * 0.45 + (x as f64 - size[0] as f64 / 2.0) * 3f64.to_radians().tan();
        if (y as f64) < horizon { [190, 210, 235, 255] } else { [50, 70, 40, 255] }
    });
    let mut h = Headless::new(lib.app(), [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "crop", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "crop.aspect", json!({"aspect": aspect}));
    let first = h.app.session.active();
    let second = h.app.session.visible_cloned().into_iter().find(|id| Some(*id) != first).expect("a second photo");
    exec(&mut h, "library.select", json!({"ids": [second.0], "active": second.0}));
    assert!(h.settle(HANG), "the second photo settles");
    (lib, h)
}

/// The lock the tool shows (long side over short side) and the crop's own proportions, in pixels.
fn ratio(h: &Headless) -> (Option<f64>, f64) {
    let id = h.app.session.active().expect("a photo");
    let photo = h.app.session.catalog.photo(id).expect("the photo");
    let r = photo.develop.crop.geometry.rect_px(f64::from(photo.width), f64::from(photo.height));
    let long = |a: f64| a.max(1.0 / a);
    (h.app.crop_tool_aspect().map(|(w, h)| long(f64::from(w) / f64::from(h))), r.width() / r.height())
}

const RATIOS: [(&str, f64); 3] = [("1x1", 1.0), ("4x5", 1.25), ("original", 1.5)];

/// Auto, by its button and by its command, on a photo with no crop yet: it turns the photo and keeps the chosen ratio,
/// locked, in the photo's orientation. With Free chosen it stays free.
#[test]
fn auto_straighten_keeps_the_chosen_ratio_locked() {
    for size in [[900, 600], [600, 900]] {
        for (aspect, want) in RATIOS {
            for button in [false, true] {
                let (_lib, mut h) = untouched_photo_with(&json!(aspect), size);
                if button {
                    let r = h.request("ui.clickWidget", json!({"id": "button:straightenAuto"}), T);
                    assert_eq!(r["ok"], true, "{r}");
                } else {
                    let r = exec(&mut h, "crop.autoStraighten", json!({}));
                    assert_eq!(r["changed"], true, "{r}");
                }
                let id = h.app.session.active().expect("a photo");
                let angle = h.app.session.develop_of(id).expect("settings").crop.geometry.angle;
                assert!(angle.abs() > 2.0, "{aspect} {size:?}: the photo was levelled ({angle})");
                let (lock, shape) = ratio(&h);
                assert!(lock.is_some_and(|l| (l - want).abs() < 0.01), "{aspect} {size:?}, button {button}: the lock is {lock:?}");
                let turned = if size[0] > size[1] { shape } else { 1.0 / shape };
                assert!((turned - want).abs() < 0.01, "{aspect} {size:?}, button {button}: the crop is {shape}");
            }
        }
    }
    let (_lib, mut h) = untouched_photo_with(&json!("free"), [900, 600]);
    exec(&mut h, "crop.autoStraighten", json!({}));
    assert_eq!(ratio(&h).0, None, "Free stays free");
}

/// A suggested crop asked for and applied by its commands on a photo with no crop yet has the chosen ratio, locked.
#[test]
fn a_suggested_crop_keeps_the_chosen_ratio_locked() {
    let (_lib, mut h) = untouched_photo_with(&json!("4x5"), [900, 600]);
    let found = exec(&mut h, "crop.suggest", json!({"maxTrim": 0.7}));
    let choice = found["suggestions"][0].clone();
    assert!(choice.is_object(), "a suggestion: {found}");
    exec(&mut h, "crop.applySuggestion", choice);
    let (lock, shape) = ratio(&h);
    assert!(lock.is_some_and(|l| (l - 1.25).abs() < 0.01), "the lock is {lock:?}");
    assert!((shape - 1.25).abs() < 0.01, "the crop is {shape}");
}

/// A flip of a photo with no crop yet cuts nothing off and leaves the tool's ratio and its lock as they were; the first
/// crop after it has that ratio (issue #575).
#[test]
fn a_flip_keeps_the_chosen_ratio_and_crops_nothing() {
    for (aspect, want) in RATIOS {
        for flip in ["photo.flipHorizontal", "photo.flipVertical"] {
            let (_lib, mut h) = untouched_photo_with(&json!(aspect), [900, 600]);
            exec(&mut h, flip, json!({}));
            let (lock, shape) = ratio(&h);
            assert!(lock.is_some_and(|l| (l - want).abs() < 0.01), "{aspect}, {flip}: the lock is {lock:?}");
            assert!((shape - 1.5).abs() < 0.01, "{aspect}, {flip}: the photo is still whole ({shape})");
            exec(&mut h, "crop.autoStraighten", json!({}));
            let (lock, shape) = ratio(&h);
            assert!(lock.is_some_and(|l| (l - want).abs() < 0.01), "{aspect}, {flip}: the lock after Auto is {lock:?}");
            assert!((shape - want).abs() < 0.01, "{aspect}, {flip}: the crop is {shape}");
            let id = h.app.session.active().expect("a photo");
            let crop = h.app.session.develop_of(id).expect("settings").crop;
            assert!(crop.flip_h || crop.flip_v, "{aspect}, {flip}: the flip stays");
        }
    }
    let (_lib, mut h) = untouched_photo_with(&json!("free"), [900, 600]);
    exec(&mut h, "photo.flipHorizontal", json!({}));
    assert_eq!(ratio(&h).0, None, "Free stays free");
}
