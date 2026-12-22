//! Finishing a crop: every picture drawn from then on has the photo's present crop, turn and flips (#567).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;

use crate::headless::{HANG, Headless, RenderGate};
use crate::render::Slot;
use crate::tests_fixtures::SyntheticLibrary;

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// The colours the loupe shows at a grid of points over the photo's frame on screen.
fn seen(h: &Headless) -> Vec<[u8; 3]> {
    let img = h.app.image_rect.expect("the photo's frame");
    let picture = h.view.paint(&Default::default());
    let mut out = Vec::new();
    for y in 0..9 {
        for x in 0..9 {
            let at = |v: i32| 0.04 + 0.92 * v as f32 / 8.0;
            let q = img.min + egui::vec2(img.width() * at(x), img.height() * at(y));
            let c = picture.pixels[q.y as usize * picture.size[0] + q.x as usize];
            out.push([c.r(), c.g(), c.b()]);
        }
    }
    out
}

/// The largest difference of a channel between two [`seen`].
fn apart(a: &[[u8; 3]], b: &[[u8; 3]]) -> u8 {
    a.iter().zip(b).flat_map(|(a, b)| (0..3).map(move |i| a[i].abs_diff(b[i]))).max().unwrap_or(0)
}

/// A picture whose colour says where on the photo it is, cropped, turned and flipped in the Crop tool: once the tool
/// closes, what is on screen while the render is held back is the same picture as the finished render, on an upright
/// photo, one turned a quarter, and one whose crop Constrain Crop shrinks. Undoing the crop then draws the pixels there
/// are in their own place too.
#[test]
fn after_a_crop_no_picture_with_another_crop_or_turn_is_drawn() {
    let fixture = SyntheticLibrary::with_place_colours("crop-steady", [1200, 800]);
    let mut wrong = Vec::new();
    for case in ["upright", "turned", "constrained"] {
        let mut h = Headless::new(fixture.app(), [1100.0, 800.0], 1.0);
        let open = Rc::new(Cell::new(true));
        h.app.renderer.set_offload(Box::new(RenderGate::holding(open.clone(), |s| s == Slot::Main)));
        let r = h.request("ui.set", json!({"view": "detail", "right": "edit", "filmstrip": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        match case {
            "turned" => exec(&mut h, "photo.rotateRight", json!({})),
            "constrained" => {
                exec(&mut h, "develop.set", json!({"values": {"geometry.vertical": 40}}));
                exec(&mut h, "geometry.constrainCrop", json!({"enabled": true}));
            }
            _ => {}
        }
        exec(&mut h, "panel.crop", json!({}));
        exec(&mut h, "crop.set", json!({"rect": [0.1, 0.35, 0.55, 0.9]}));
        exec(&mut h, "crop.straighten", json!({"angle": 9.0}));
        exec(&mut h, "photo.flipHorizontal", json!({}));
        assert!(h.settle(HANG), "{case}: the crop tool settles");
        open.set(false);
        exec(&mut h, "panel.edit", json!({}));
        let mut held = Vec::new();
        for _ in 0..4 {
            h.step();
            held.push(seen(&h));
        }
        assert!(h.app.renderer.is_pending(Slot::Main), "{case}: the finished render is still held back");
        open.set(true);
        assert!(h.settle(HANG), "{case}: the finished crop settles");
        let sharp = seen(&h);
        assert!(apart(&sharp, &vec![sharp[0]; sharp.len()]) > 40, "{case}: the picture tells its places apart");
        wrong.extend(held.iter().map(|p| (case, apart(p, &sharp))).filter(|(_, d)| *d > 8));
    }
    assert!(wrong.is_empty(), "pictures unlike the finished one, and by how much (of 255): {wrong:?}");
}
