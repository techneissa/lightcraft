//! Issue #490: a box drawn around an object reaches the model in its photo coordinates, and the mask keeps it.
#![cfg(feature = "sam")]

use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, ObjectBox};
use lightcraft_geom::Point;
use serde_json::json;

use crate::Session;
use crate::segment::worker::Kind;

/// The demo session with a model folder that looks installed and a stub segmenter that keeps what reaches it.
fn stubbed(name: &str) -> (Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-sam3-boxes-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in [lightcraft_segment::WEIGHTS_FILE, "vocab.json", "merges.txt"] {
        std::fs::write(dir.join(f), b"").unwrap();
    }
    let mut s = Session::with_demo();
    s.segmenter.dir = Some(dir.clone());
    *s.segmenter.worker.shared.stub.lock().unwrap() = Some(Vec::new());
    (s, dir)
}

/// The clicks and boxes of the last request that reached the model.
fn last_prompt(s: &Session) -> (Vec<lightcraft_segment::Click>, Vec<lightcraft_segment::BoxPrompt>) {
    let seen = s.segmenter.worker.shared.stub.lock().unwrap();
    match seen.as_ref().and_then(|v| v.last()) {
        Some(Kind::Clicks(clicks, boxes)) => (clicks.clone(), boxes.clone()),
        _ => panic!("no Object request reached the model"),
    }
}

fn object(s: &Session) -> (Vec<Point>, Vec<ObjectBox>, bool) {
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap();
    match &d.masks[0].components[0].shape {
        MaskShape::Object { hint, boxes, seg, .. } => (hint.clone(), boxes.clone(), seg.is_some()),
        other => panic!("not an Object: {other:?}"),
    }
}

fn near(a: f32, b: f64) -> bool {
    (f64::from(a) - b).abs() < 1e-4
}

#[test]
fn a_box_reaches_the_model_in_photo_coordinates_and_is_saved() {
    let (mut s, dir) = stubbed("on-photo");
    s.execute("mask.add", &json!({"kind": "object"})).unwrap();
    // corners in any order
    s.execute("mask.objectPoint", &json!({"box": {"x0": 0.7, "y0": 0.6, "x1": 0.2, "y1": 0.1}})).unwrap();
    let (clicks, boxes) = last_prompt(&s);
    assert!(clicks.is_empty());
    let [b] = boxes[..] else { panic!("{boxes:?}") };
    assert!(b.positive && near(b.x0, 0.2) && near(b.y0, 0.1) && near(b.x1, 0.7) && near(b.y1, 0.6), "{b:?}");
    let (_, saved, selected) = object(&s);
    assert_eq!(saved, vec![ObjectBox { x0: 0.2, y0: 0.1, x1: 0.7, y1: 0.6, exclude: false }]);
    assert!(selected);

    // ⌥-drag: a box that takes its object away, sent with the first
    s.execute("mask.objectPoint", &json!({"box": {"x0": 0.3, "y0": 0.2, "x1": 0.4, "y1": 0.3}, "exclude": true})).unwrap();
    let (_, boxes) = last_prompt(&s);
    assert_eq!(boxes.iter().map(|b| b.positive).collect::<Vec<_>>(), [true, false]);
    assert!(object(&s).1[1].exclude);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An old mask on a transformed (turned) and flipped photo: the box drawn on its frame reaches the model as the box on
/// the photo around all of it, mapped as a click is.
#[test]
fn a_box_on_a_rotated_cropped_frame_maps_onto_the_photo() {
    let (mut s, dir) = stubbed("rotated");
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    d.crop.geometry.angle = 12.0;
    d.crop.flip_h = true;
    d.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.1, y0: 0.15, x1: 0.8, y1: 0.75 };
    let p = Point::new(0.3, 0.4);
    d.masks = vec![Mask {
        id: 1,
        on_photo: false,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Object { hint: vec![p], exclude: Vec::new(), boxes: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 },
        }],
        ..Default::default()
    }];
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    s.active_mask = Some(1);
    s.execute("mask.objectPoint", &json!({"box": {"x0": 0.4, "y0": 0.3, "x1": 0.6, "y1": 0.5}})).unwrap();

    let photo = s.catalog.photo(id).unwrap();
    let frame = lightcraft_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, &d, false, None);
    let f = frame.for_mask(true);
    let corners = [(0.4, 0.3), (0.6, 0.3), (0.6, 0.5), (0.4, 0.5)].map(|(x, y)| f.norm_to_mask(Point::new(x, y)));
    let want = ObjectBox::around(corners, false).unwrap();
    assert!(want.x0 > 0.0 && want.x1 < 1.0 && want.y0 > 0.0 && want.y1 < 1.0, "the box stays inside the photo: {want:?}");
    let (clicks, boxes) = last_prompt(&s);
    let [b] = boxes[..] else { panic!("{boxes:?}") };
    assert!(near(b.x0, want.x0) && near(b.y0, want.y0) && near(b.x1, want.x1) && near(b.y1, want.y1), "{b:?} vs {want:?}");
    // the stored click went onto the photo with it
    let q = f.norm_to_mask(p);
    assert!(clicks.iter().any(|c| c.positive && near(c.x, q.x) && near(c.y, q.y)), "{clicks:?} vs {q:?}");
    let (_, saved, _) = object(&s);
    assert!(s.develop_of(id).unwrap().masks[0].on_photo);
    let [k] = saved[..] else { panic!("{saved:?}") };
    assert!([(k.x0, want.x0), (k.y0, want.y0), (k.x1, want.x1), (k.y1, want.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-7), "{k:?} vs {want:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
