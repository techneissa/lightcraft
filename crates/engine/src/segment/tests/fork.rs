//! The fork's tests of `segment.rs`.

#[cfg(feature = "sam")]
use super::*;

/// A session whose model folder looks installed (the worker is never asked in these tests: results are sent by hand).
#[cfg(feature = "sam")]
pub(super) fn session_with_a_model(name: &str) -> (Session, std::path::PathBuf) {
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let dir = std::env::temp_dir().join(format!("lc-test-sam-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.safetensors"), b"\x10\x00\x00\x00\x00\x00\x00\x00{}").unwrap();
    std::fs::write(dir.join("vocab.json"), b"{}").unwrap();
    std::fs::write(dir.join("merges.txt"), b"#version: 0.2\n").unwrap();
    s.segmenter.dir = Some(dir.clone());
    assert!(s.segmenter.installed());
    (s, dir)
}

#[cfg(feature = "sam")]
fn concept_outcome(photo: PhotoId, mask: Option<u32>, kind: &str, invert: bool, seg: SegMask) -> worker::Outcome {
    let tag = Tag::NewConcept {
        photo,
        mask,
        op: "add".into(),
        name: None,
        kind: kind.into(),
        invert,
        component_invert: false,
        model: birefnet::SelectionModel::Sam3,
    };
    worker::Outcome { id: 0, tag, result: Ok(Some(seg)), superseded: false, notice: None, detail: Vec::new() }
}

/// Issue #281: a Describe limited to the zoomed-in area is asked as a zoomed-in pass over that area, shown as work
/// the user waits for (not as a detail pass), and the mask it adds keeps the area.
#[cfg(feature = "sam")]
#[test]
fn a_describe_in_an_area_asks_there_and_keeps_the_area() {
    let (mut s, dir) = session_with_a_model("describe-area");
    let photo = s.active().unwrap();
    let area = [0.1, 0.2, 0.3, 0.4];
    let r = s.execute("mask.add", &serde_json::json!({"kind": "prompt", "text": "eye", "region": area})).unwrap();
    assert_eq!(r["pending"], true);
    let job = s.segmenter.in_flight.last().unwrap();
    assert!(matches!(&job.tag, Tag::NewPrompt { region: Some(r), .. } if *r == area), "{:?}", job.tag);
    assert!(!job.detail, "the user waits for it");
    let tag = job.tag.clone();
    let outcome = |result| worker::Outcome { id: 0, tag: tag.clone(), result, superseded: false, notice: None, detail: Vec::new() };
    s.segmenter.results.0.send(outcome(Ok(Some(SegMask::from_logits_in(4, &[5.0; 16], area))))).unwrap();
    assert!(s.segment_poll().changed);
    assert_eq!(s.develop_of(photo).unwrap().masks[0].components[0].shape.region(), Some(area));
    s.segmenter.results.0.send(outcome(Ok(None))).unwrap();
    let said = s.segment_poll().messages;
    assert!(said.iter().any(|m| m.contains("found in the zoomed area")), "{said:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Subject, Sky and Background wait for SAM 3 like Describe: no rough mask shows meanwhile, the work has a row in
/// the activity stack, and the mask appears with its stored segmentation (Background turned around).
#[cfg(feature = "sam")]
#[test]
fn concept_masks_are_added_when_sam_has_found_them() {
    let (mut s, dir) = session_with_a_model("concept");
    let photo = s.active().unwrap();
    for kind in ["subject", "sky", "background"] {
        let r = s.execute("mask.add", &serde_json::json!({"kind": kind})).unwrap();
        assert_eq!(r["pending"], true, "{kind} is queued in background mode");
    }
    assert_eq!(s.segmenter.in_flight.len(), 3, "three jobs queued");
    assert!(s.develop_of(photo).unwrap().masks.is_empty(), "no mask (and no rough one) before SAM 3 has found it");
    let rows: Vec<_> = s.activity.list().into_iter().filter(|t| t.kind == "segment").collect();
    assert_eq!(rows.len(), 3, "each job has a row in the activity stack: {rows:?}");

    let seg = SegMask::from_logits(4, &[5.0; 16]);
    s.segmenter.results.0.send(concept_outcome(photo, None, "subject", false, seg.clone())).unwrap();
    let polled = s.segment_poll();
    assert!(polled.changed);
    let d = s.develop_of(photo).unwrap();
    let MaskShape::Subject { seg: Some(stored), .. } = &d.masks[0].components[0].shape else { panic!("expected a Subject with its segmentation") };
    assert_eq!(stored.side, 4);
    assert!(s.segmenter.in_flight.iter().all(|j| j.id != 0), "the finished job is gone");

    // Background: the subject turned around
    s.segmenter.results.0.send(concept_outcome(photo, None, "background", true, seg.clone())).unwrap();
    s.segment_poll();
    let d = s.develop_of(photo).unwrap();
    let MaskShape::Background { seg: Some(stored), .. } = &d.masks[1].components[0].shape else {
        panic!("expected a Background with its segmentation")
    };
    assert_eq!(stored.logits().unwrap().iter().map(|l| l.signum()).collect::<Vec<_>>(), vec![-1.0; 16], "everything but the subject");

    // deleting every mask cancels what is still running
    s.execute("mask.deleteAll", &serde_json::json!({})).unwrap();
    assert!(!s.segmenter.busy() && !s.segmenter.analyzing());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nothing found: a message, never a rough mask. A job whose mask was deleted meanwhile is cancelled.
#[cfg(feature = "sam")]
#[test]
fn concept_masks_report_nothing_found_and_follow_their_mask() {
    let (mut s, dir) = session_with_a_model("concept-none");
    let photo = s.active().unwrap();
    s.execute("mask.add", &serde_json::json!({"kind": "radial"})).unwrap();
    let mid = s.active_mask.unwrap();
    s.execute("mask.addComponent", &serde_json::json!({"id": mid, "op": "add", "kind": "sky"})).unwrap();
    assert_eq!(s.segmenter.in_flight.len(), 1);
    let none = worker::Outcome {
        id: s.segmenter.in_flight[0].id,
        tag: Tag::NewConcept {
            photo,
            mask: Some(mid),
            op: "add".into(),
            name: None,
            kind: "sky".into(),
            invert: false,
            component_invert: false,
            model: birefnet::SelectionModel::Sam3,
        },
        result: Ok(None),
        superseded: false,
        notice: None,
        detail: Vec::new(),
    };
    s.segmenter.results.0.send(none).unwrap();
    let polled = s.segment_poll();
    assert!(!polled.changed && polled.messages.iter().any(|m| m.contains("No sky was found")), "{:?}", polled.messages);
    assert_eq!(s.develop_of(photo).unwrap().masks[0].components.len(), 1, "no rough part was added");

    // the mask is deleted while SAM 3 works: the job is cancelled, its row goes
    s.execute("mask.addComponent", &serde_json::json!({"id": mid, "op": "add", "kind": "subject"})).unwrap();
    assert_eq!(s.segmenter.in_flight.len(), 1);
    s.execute("mask.delete", &serde_json::json!({"id": mid})).unwrap();
    assert!(s.segmenter.in_flight.is_empty(), "cancelled with its mask");
    assert!(s.activity.list().iter().all(|t| t.kind != "segment"), "no row is left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ⌘Z of a slider change while Sky runs does not cancel the run: only commands that take masks away (or a photo
/// change) cancel what is still running.
#[cfg(feature = "sam")]
#[test]
fn undoing_a_slider_change_keeps_a_selection_running() {
    let (mut s, dir) = session_with_a_model("undo-slider");
    s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 0.5})).unwrap();
    s.execute("mask.add", &serde_json::json!({"kind": "sky"})).unwrap();
    assert_eq!(s.segmenter.in_flight.len(), 1, "Sky is running");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(s.segmenter.in_flight.len(), 1, "the slider's undo leaves it running");
    // taking the masks away does cancel it: deleting the only mask, or resetting the photo
    s.execute("mask.add", &serde_json::json!({"kind": "radial"})).unwrap();
    s.execute("mask.deleteAll", &serde_json::json!({})).unwrap();
    assert!(s.segmenter.in_flight.is_empty(), "cancelled");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `mask.update` with a Subject, Sky or Background shape asks SAM 3 for it like `mask.add` does (MCP, CLI), so the
/// part is not left as the rough mask; without the model it still works as before.
#[cfg(feature = "sam")]
#[test]
fn updating_a_part_to_sky_uses_the_model_when_there_is_one() {
    let update = serde_json::json!({"shape": {"kind": "sky"}});
    let (mut s, dir) = session_with_a_model("update-sky");
    s.segmenter.background = false;
    s.execute("mask.add", &serde_json::json!({"kind": "radial"})).unwrap();
    // (the fake model folder can't load: the model is asked, and its error comes back)
    let e = s.execute("mask.update", &update).unwrap_err().to_string();
    assert!(e.to_lowercase().contains("sam") || e.contains("model"), "the model was asked: {e}");
    let _ = std::fs::remove_dir_all(&dir);

    let mut none = Session::with_demo();
    none.segmenter.background = false;
    none.execute("mask.add", &serde_json::json!({"kind": "radial"})).unwrap();
    none.execute("mask.update", &update).unwrap();
    let d = none.develop_of(none.active().unwrap()).unwrap();
    assert!(matches!(d.masks[0].components[0].shape, MaskShape::Sky { seg: None, .. }), "no model: the rough mask, as before");
}
