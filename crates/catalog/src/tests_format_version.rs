//! Issue #102: catalog format versions. Older formats load and are upgraded; a newer format is
//! refused with a clear error and left untouched (never read in part, truncated or set aside).

use crate::journal::{LOG, SNAPSHOT, VERSION, encode_record};
use crate::*;

fn photo(c: &mut Catalog) -> Op {
    let id = c.alloc_photo_id();
    Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "p.jpg", "JPEG", 4, 3, "2026-01-01")) }
}

/// A catalog with two photos and the log line for a third op on top of it.
fn legacy_parts() -> (Catalog, String, Catalog) {
    let mut c = Catalog::new();
    for _ in 0..2 {
        let op = photo(&mut c);
        c.apply(op).unwrap();
    }
    let base = c.clone();
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 4 };
    c.apply(op.clone()).unwrap();
    (base, format!("{}\n", encode_record(3, &op)), c)
}

fn snapshot_version(m: &MemStore) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    v["version"].as_u64().unwrap()
}

#[test]
fn v1_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":1,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (mut j, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(1)));
    // rewritten in this format before anything is appended
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
    assert!(m.get(LOG).unwrap().is_empty());
    assert_eq!(j.seq(), 3);
    j.append(&[Op::SetLabelName { label: ColorLabel::ALL[0], name: Some("x".into()) }]).unwrap();
    drop(j);
    let (_, _, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!((r.replayed, r.upgraded_from), (1, None));
}

/// A library saved before albums could be ordered by hand opens as it was and is rewritten in the current format.
#[test]
fn v2_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":2,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(2)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A library saved before keywords could be listed on their own opens as it was and is rewritten
/// in the current format.
#[test]
fn v3_library_loads_and_is_upgraded() {
    let (base, log, full) = legacy_parts();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":3,\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes());
    m.set(LOG, log.into_bytes());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!((r.replayed, r.upgraded_from), (1, Some(3)));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A v6 library (before preview-only photos recorded which version decided it, #662) opens with
/// an empty stamp on its preview-only photos, so they are rechecked once, and is rewritten in the
/// current format.
#[test]
fn v6_preview_only_photo_loads_unstamped_and_is_upgraded() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/p/a.cr3".into() }, "a.cr3", "CR3", 160, 120, "2026-01-01");
    p.kind = MediaKind::Raw;
    p.preview_only = Some("Cr3 files are not decoded yet".into());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let snap = c.to_snapshot();
    assert!(!snap.contains("preview_checked"), "an empty stamp isn't written");
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":6,\"seq\":1,\"catalog\":{snap}}}\n").into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    let p = loaded.photo(id).unwrap();
    assert_eq!(p.preview_only.as_deref(), Some("Cr3 files are not decoded yet"));
    assert_eq!(p.preview_checked, "");
    assert_eq!(r.upgraded_from, Some(6));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

#[test]
fn versionless_log_only_library_is_upgraded() {
    let mut c = Catalog::new();
    let op = photo(&mut c);
    c.apply(op.clone()).unwrap();
    let m = MemStore::new();
    m.set(LOG, format!("{}\n", encode_record(1, &op)).into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(loaded.to_snapshot(), c.to_snapshot());
    assert_eq!(r.upgraded_from, Some(0));
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

/// A new library gets a snapshot in this format at once, so an older build never sees a bare log
/// it would read in part.
#[test]
fn new_library_is_written_in_this_format() {
    let m = MemStore::new();
    let (_, _, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.created);
    assert_eq!(r.upgraded_from, None);
    assert_eq!(snapshot_version(&m), u64::from(VERSION));
}

fn assert_refused_untouched(m: &MemStore) {
    let before = m.files.lock().unwrap().clone();
    let e = Journal::open(Box::new(m.clone())).err().expect("refused");
    assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
    let msg = e.to_string();
    assert!(msg.contains("newer version of LightCraft") && msg.contains("left unchanged"), "{msg}");
    assert_eq!(*m.files.lock().unwrap(), before, "nothing modified, nothing renamed");
}

#[test]
fn newer_snapshot_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog-fork\",\"version\":{},\"seq\":2,\"catalog\":{}}}\n", VERSION + 1, base.to_snapshot()).into_bytes(),
    );
    m.set(LOG, log.into_bytes());
    assert_refused_untouched(&m);
    // even when its catalog doesn't parse as this version's
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog-fork\",\"version\":{},\"seq\":2,\"catalog\":{{\"photos\":7}}}}\n", VERSION + 1).into_bytes(),
    );
    assert_refused_untouched(&m);
    let e = Journal::open(Box::new(m)).err().unwrap().to_string();
    assert!(e.contains(&format!("v{}", VERSION + 1)), "{e}");
}

/// A log record with a valid CRC whose op this version doesn't know: refused, not taken for a
/// torn tail (truncated) or damage (renamed) — wherever it is in the log.
#[test]
fn unknown_op_in_the_log_is_refused_untouched() {
    let (base, log, _) = legacy_parts();
    let future = |seq: u64| {
        let body = r#"{"op":"fromTheFuture","id":1,"what":"something new"}"#;
        format!("{{\"seq\":{seq},\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes()))
    };
    let snap = format!("{{\"format\":\"lightcraft-catalog-fork\",\"version\":{VERSION},\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot());
    let id = base.photos().next().unwrap().id;
    let after = format!("{}\n", encode_record(5, &Op::SetRating { id, rating: 1 }));
    for log in [format!("{log}{}", future(4)), format!("{log}{}{after}", future(4)), format!("{}{log}", future(3))] {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap.clone().into_bytes());
        m.set(LOG, log.into_bytes());
        assert_refused_untouched(&m);
    }
    // a known op with a field of an unknown shape is "newer" too
    let body = r#"{"op":"setRating","id":1,"rating":"five stars"}"#;
    let m = MemStore::new();
    m.set(SNAPSHOT, snap.into_bytes());
    m.set(LOG, format!("{log}{{\"seq\":4,\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes())).into_bytes());
    assert_refused_untouched(&m);
}

/// A CRC mismatch is still damage / a torn tail (not "newer").
#[test]
fn bad_crc_is_still_a_torn_tail() {
    let (base, log, _) = legacy_parts();
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!("{{\"format\":\"lightcraft-catalog-fork\",\"version\":{VERSION},\"seq\":2,\"catalog\":{}}}\n", base.to_snapshot()).into_bytes(),
    );
    let body = r#"{"op":"fromTheFuture"}"#;
    m.set(LOG, format!("{log}{{\"seq\":4,\"crc\":1,\"op\":{body}}}\n").into_bytes());
    let (_, _, r) = Journal::open(Box::new(m)).unwrap();
    assert!(r.torn_bytes > 0 && r.damaged.is_none(), "{r:?}");
}

/// LT1 / T20 (fork): local camera profiles. A v10 library holds develop settings with `camera_colour` `local` (plus
/// `camera_profile`) and `macos`. A build that only knows the older enum (a mirror of it here) cannot read those
/// bodies, which is why the header says 10: such a build refuses the library as "newer", never as damaged.
#[test]
fn local_and_macos_colour_need_format_v10_and_older_builds_get_newer_not_corrupt() {
    /// The `camera_colour` of v9: what an older build's settings parser accepts.
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    #[serde(rename_all = "lowercase")]
    enum V9Colour {
        Auto,
        Colorimetric,
    }
    /// The newest format an older build reads.
    const OLDEST_BUILD_MAX: u32 = 9;
    // (a library with `local` or `macos` must carry a header an older build refuses: since 2026-11-09 the fork's own
    // format name, which every build refuses before reading the catalog; before it, a version above 9)
    const _: () = assert!(crate::fork_format::LEGACY_FORK_MAX > OLDEST_BUILD_MAX);

    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for (colour, profile) in [("local", Some("A7 V Chart")), ("macos", None), ("colorimetric", None)] {
        let op = photo(&mut c);
        c.apply(op).unwrap();
        let id = c.photos().last().unwrap().id;
        let mut s = lightcraft_develop::DevelopSettings::default();
        s.profile.camera_colour = serde_json::from_value(serde_json::json!(colour)).unwrap();
        s.profile.camera_profile = profile.map(Into::into);
        c.apply(Op::SetDevelop { id, settings: Arc::new(s), label: "Profile".into(), edited: None }).unwrap();
        ids.push(id);
    }
    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_eq!(snapshot_version(&m), u64::from(VERSION), "written in the fork's own format");
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(r.upgraded_from, None);
    for (id, want) in ids.iter().zip(["local", "macos", "colorimetric"]) {
        let p = &loaded.photo(*id).unwrap().develop.profile;
        assert_eq!(serde_json::to_value(p.camera_colour).unwrap(), serde_json::json!(want));
    }
    assert_eq!(loaded.photo(ids[0]).unwrap().develop.profile.camera_profile.as_deref(), Some("A7 V Chart"));
    // what an older build would do with the bodies: fail to parse them (so the header is what keeps it out)
    assert!(serde_json::from_value::<V9Colour>(serde_json::json!("local")).is_err());
    assert!(serde_json::from_value::<V9Colour>(serde_json::json!("macos")).is_err());
    // a reader limited to the older format: the header check fires first, on a body it could not parse either (the
    // format name: older builds refuse it before reading anything else)
    let v: serde_json::Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    assert_eq!(v["format"].as_str(), Some(crate::fork_format::FORK_FORMAT), "a name older builds don't know");
    // and this build, given a snapshot one above itself that holds a colour it does not know, says Newer too
    let m = MemStore::new();
    m.set(
        SNAPSHOT,
        format!(
            "{{\"format\":\"lightcraft-catalog-fork\",\"version\":{},\"seq\":0,\"catalog\":{{\"photos\":[{{\"profile\":{{\"camera_colour\":\"fromTheFuture\"}}}}]}}}}\n",
            VERSION + 1
        )
        .into_bytes(),
    );
    assert_refused_untouched(&m);
}

/// A v9 library (written before local profiles and macOS Colour) opens as it was, with its Camera Matching and
/// Colorimetric photos untouched and no profile id, and is rewritten in the current format.
#[test]
fn v9_library_loads_and_is_upgraded() {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for colour in ["auto", "colorimetric"] {
        let op = photo(&mut c);
        c.apply(op).unwrap();
        let id = c.photos().last().unwrap().id;
        let mut s = lightcraft_develop::DevelopSettings::default();
        s.profile.camera_colour = serde_json::from_value(serde_json::json!(colour)).unwrap();
        c.apply(Op::SetDevelop { id, settings: Arc::new(s), label: "Profile".into(), edited: None }).unwrap();
        ids.push(id);
    }
    let snap = c.to_snapshot();
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lightcraft-catalog\",\"version\":9,\"seq\":2,\"catalog\":{snap}}}\n").into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.replayed, r.upgraded_from), (0, Some(9)));
    assert_eq!(loaded.to_snapshot(), snap, "nothing about the photos changes");
    for (id, want) in ids.iter().zip(["auto", "colorimetric"]) {
        let p = &loaded.photo(*id).unwrap().develop.profile;
        assert_eq!((serde_json::to_value(p.camera_colour).unwrap(), p.camera_profile.clone()), (serde_json::json!(want), None));
    }
    assert_eq!(snapshot_version(&m), u64::from(VERSION), "rewritten in the current format");
}

/// Guard for the version rule (see `journal` → *Format versions*): adding an [`Op`] variant breaks
/// this match. When it does, bump `journal::VERSION`, add a row to the format table, and add the
/// variant here under the new version. A version that only adds serialized fields raises
/// `NEWEST_FIELDS` instead.
#[test]
fn op_variants_are_versioned() {
    fn since(op: &Op) -> u32 {
        match op {
            Op::AddPhoto { .. }
            | Op::RemovePhoto { .. }
            | Op::SetRating { .. }
            | Op::SetFlag { .. }
            | Op::SetLabel { .. }
            | Op::SetDevelop { .. }
            | Op::SetMeta { .. }
            | Op::SetDeleted { .. }
            | Op::SetLocal { .. }
            | Op::SetVersions { .. }
            | Op::SetHistory { .. }
            | Op::PushHistory { .. }
            | Op::AddAlbum { .. }
            | Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumPhotos { .. }
            | Op::SetAlbumCover { .. }
            | Op::SetAlbumRules { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetCaptured { .. }
            | Op::SetAnalysis { .. }
            | Op::SetFile { .. }
            | Op::Relink { .. }
            | Op::SetContent { .. }
            | Op::SetLabelName { .. }
            | Op::Batch { .. } => 1,
            Op::SetBrowsed { .. } => 2,
            Op::SetAlbumOrder { .. } => 3,
            Op::SetEmbeddedLens { .. } => 4,
            Op::SetKeyword { .. } => 5,
            Op::SetFolderRecord { .. } => 6,
            Op::SetAsShotWb { .. } => 7,
            Op::SetHistoryCursor { .. } => 8,
        }
    }
    /// In `lightcraft-catalog` numbers: v14: `Meta.exif`, the edited camera / lens / exposure values (fork; v13:
    /// `profile.camera_colour = local | macos` and `profile.camera_profile` in the develop settings; official v13:
    /// Lens Blur in develop settings and mask adjustments; v12:
    /// `Catalog.grids` and `SegMask.grid`, shared by a snapshot's masks (#2154); v11: `EmbeddedLens.source`; v10:
    /// `Mask.on_photo`).
    const NEWEST_FIELDS: u32 = 14;
    /// In the fork's own numbers (`lightcraft-catalog-fork`, from 2026-11-09): v1 adds nothing to v14; v2: develop and History log
    /// records and `Photo.history` steps as patches (`journal_delta`, `history_serde`, #77). A later fork
    /// op or field raises this and `fork_format::VERSION` (and is matched above under no official number). v3: the
    /// develop settings' `look`, Match Look's residual Look (#90). v4: `Mask.decontaminate` (#115). v5: Select People's `MaskShape::People` `face`, `seg`,
    /// `detail` and `edge`, its grids in the shared table (#123).
    /// v6: Face Reshape's sliders in the `fork_retouch` block (`fork/retouch-reshape.md`).
    /// v7: Portrait Background's `blur`, `swap`, `clean` and `with` (#141). v8: the Portrait tab's Refine strokes,
    /// `fork_retouch.refine` and `fork_retouch.faces[].refine` (#99). v9: `Analysis.eyes`, Assisted Culling's eyes
    /// (`fork/ai-culling.md`). v10: the official v13's Lens Blur fields. v11: Relight's `fork_relight` block (#288). v12: its list of lights (#299). v13: each light's gel, pattern and haze (#302). v14: each light's type and its numbers (#300). v15: a Rim's side, `rimAngle` and `rimSide` (#319). v16: each light's shadows (#315). v17: a pattern's openness, `patternOpen` (#316). v18: each light's Forward Scatter and Dust (#317). v19: each light's Low Mist, Mist Height and Distance Fade (#331). v20: a softbox's aim, `boxAimH` and `boxAimV` (#335). v21: a spot's `spotSharp` and each light's `source` (#334). v22: Relight's underwater look, the `water` object of `fork_relight` (#333). v23: each light's Edge Glow and Sunburst (#332). v24: a sun's Sky Rays, their shape and centre, and Opposite Rays (#330). v25: `reflection.area` as a list of boxes (#363). v26: Recolor's `fork_color_swaps` list (#460). v27: Keep Color's `fork_keep_color` block (#492).
    const NEWEST_FORK_FIELDS: u32 = 27;
    let newest = since(&Op::SetHistoryCursor { id: PhotoId(1), cursor: None });
    assert_eq!(newest.max(NEWEST_FIELDS), crate::fork_format::LEGACY_FORK_MAX, "the newest official-numbered op or field");
    assert_eq!(NEWEST_FORK_FIELDS, VERSION, "the newest fork op's or fields' version must be the current format version");
}
