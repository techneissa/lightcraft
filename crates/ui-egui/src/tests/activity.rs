//! Issues #345, #295: every long-running task is listed by the ring in the top bar, with ✕ to cancel.

use std::time::Duration;

use lightcraft_engine::activity::{Cancel, TaskInfo, Unit};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::activity::count_text;
use crate::{LightcraftApp, Services};

// generous: merges and renders run on worker threads that a busy machine (a full workspace test run) slows a lot
const T: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_secs(120);

/// Build a headless instance with the procedural demo library loaded.
fn demo() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // let the first renders finish: a render still running when the test binary exits can crash in the
    // GPU driver's teardown (the preview pool doesn't join its workers)
    h.settle(T);
    h
}

/// Tests that start their own activity tasks do not need a catalog or initial photo renders.
fn activity_only() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.step_until(T, |h| h.app.fonts_ready), "the activity fixture accepts input");
    h
}

/// Check whether a widget with the given identifier is registered.
fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// The ring shows a task once it is half a second old.
fn wait_visible(h: &mut Headless) {
    std::thread::sleep(Duration::from_millis(600));
    h.step();
    h.step();
}

/// Click a widget and let the synthetic events (move, press, release) play out.
fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    for _ in 0..4 {
        h.step();
    }
}

/// Click the ring, so its list (with ✕) is open.
fn open_ring(h: &mut Headless) {
    click(h, "icon:activityRing");
}

#[test]
fn task_transitions_wake_an_idle_window_but_progress_does_not() {
    let h = activity_only();
    let ctx = &h.view.ctx;
    let (wake, requests) = std::sync::mpsc::channel();
    ctx.set_request_repaint_callback(move |info| {
        if info.viewport_id == egui::ViewportId::ROOT && info.delay.is_zero() {
            let _ = wake.send(());
        }
    });
    let settle = || {
        for _ in 0..3 {
            let _ = ctx.run_logic(&egui::RawInput::default(), |_| {});
        }
        requests.try_iter().for_each(drop);
    };
    settle();
    let task = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    assert!(requests.try_recv().is_ok(), "start");
    settle();
    task.progress(1, 10);
    task.detail("first file");
    assert!(requests.try_recv().is_err(), "counts and details wait for the next progress frame");
    h.app.session.activity.cancel(task.id()).unwrap();
    assert!(requests.try_recv().is_ok(), "cancel");
    settle();
    std::thread::spawn(move || drop(task)).join().unwrap();
    assert!(requests.try_recv().is_ok(), "the worker finished");
}

/// (fork) The ring turns while no task knows its total; once it follows a count it only asks for a frame at the pace the
/// counts are read, as upstream's bars do.
#[test]
fn a_known_total_does_not_keep_the_ring_drawing_fast() {
    let mut h = activity_only();
    let task = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let ctx = h.view.ctx.clone();
    let mut time = h.time();
    let mut delay = |app: &mut LightcraftApp| {
        let mut after = Duration::ZERO;
        // Let the ring settle before looking at what it schedules.
        for _ in 0..5 {
            time += 1.0;
            let raw = egui::RawInput { time: Some(time), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                crate::panels::activity::poll(app, ui.ctx());
                let tasks = crate::panels::activity_ring::tasks(app);
                let t = crate::theme::Tokens::get(ui.ctx());
                let bar = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 40.0));
                crate::panels::activity_ring::show(app, ui, &t, bar, 20.0, &tasks);
            });
            out.textures_delta.clear();
            after = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        }
        after
    };
    let sweeping = delay(&mut h.app);
    task.progress(1, 5);
    let counted = delay(&mut h.app);
    assert!(!counted.is_zero() && counted < Duration::MAX, "progress asks for a future frame");
    assert!(counted > sweeping, "a counted ring draws less often than a turning one: {counted:?} vs {sweeping:?}");
}

#[test]
fn the_ring_appears_after_half_a_second_and_cancels_by_click() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    g.progress(2, 5);
    h.step();
    // a frame on a loaded machine can outlast the half second: only judge a task still young after it
    if h.app.session.activity.list()[0].age_ms < crate::panels::activity::SHOW_AFTER_MS {
        assert!(!has(&h, "icon:activityRing"), "not before 0.5 s");
    }
    wait_visible(&mut h);
    assert!(has(&h, "icon:activityRing"));
    open_ring(&mut h);
    click(&mut h, &format!("activity:cancel:{}", g.id()));
    assert!(g.is_cancelled());
    let inspect = h.request("ui.inspect", json!({}), T);
    assert_eq!(inspect["result"]["activity"][0]["cancelling"], true, "{}", inspect["result"]["activity"]);
}

#[test]
fn tasks_that_cannot_stop_have_no_cross() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("faces", "Finding faces", Cancel::No);
    wait_visible(&mut h);
    open_ring(&mut h);
    assert!(has(&h, "icon:activityRing"));
    assert!(!has(&h, &format!("activity:cancel:{}", g.id())));
}

#[test]
fn count_text_by_unit() {
    let mut t = TaskInfo {
        id: 1,
        kind: "export",
        label: "Exporting".into(),
        done: 3,
        total: 25,
        unit: Unit::Count,
        detail: String::new(),
        cancellable: true,
        cancelling: false,
        age_ms: 600,
        parent: None,
        batch: false,
        failed: 0,
        background: false,
        eta_ms: None,
        waiting: false,
        place: 0,
        lane: None,
    };
    assert_eq!(count_text(&t), "3 of 25");
    (t.done, t.total, t.unit) = (12 * 1_048_576, 340 * 1_048_576, Unit::Bytes);
    assert_eq!(count_text(&t), "12 of 340 MB");
    (t.done, t.total, t.unit) = (400, 1000, Unit::Percent);
    assert_eq!(count_text(&t), "40 %");
    t.total = 0;
    assert_eq!(count_text(&t), "");
}

/// a batch is one task with the time left and the failures; its photos are not listed; when it ends,
/// what it did shows once as a message.
#[test]
fn a_batch_is_one_line_in_the_ring_and_says_how_it_went() {
    use crate::panels::activity::{eta_text, summary_text};
    assert_eq!(eta_text(20_000), "less than a minute left");
    assert_eq!(eta_text(6 * 60_000), "about 6 min left");
    assert_eq!(eta_text(150 * 60_000), "about 2 h 30 min left");
    let mut h = demo();
    let b = h.app.session.activity.start_batch("denoise", "AI Denoise", Cancel::Yes);
    b.progress(0, 200);
    std::thread::sleep(Duration::from_millis(30));
    b.item_done();
    b.item_failed("IMG_0002.CR3: the file is damaged");
    let photo = b.child("denoise", "AI Denoise");
    photo.detail("IMG_0003.CR3");
    wait_visible(&mut h);
    let ring = crate::panels::activity_ring::tasks(&h.app);
    assert_eq!(ring.len(), 1, "the photo's task is under its batch: {ring:?}");
    let line = crate::panels::activity_ring::line(&ring[0]);
    assert!(line.contains("2 of 200") && line.contains("about ") && line.contains("1 failed"), "{line}");
    // the batch ends: its summary shows once
    drop(photo);
    drop(b);
    h.step();
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert_eq!(toast, "AI Denoise: 1 done, 1 failed: IMG_0002.CR3: the file is damaged");
    h.app.ui.toast = None;
    h.step();
    assert!(h.app.ui.toast.is_none(), "said once");
    // a job that reports itself (an export) isn't repeated
    let e = h.app.session.activity.start_batch("export", "Exporting", Cancel::Yes);
    e.reports_itself();
    e.item_done();
    drop(e);
    h.step();
    assert!(h.app.ui.toast.is_none());
    let s = h.app.session.activity.finished();
    assert_eq!(summary_text(s.last().unwrap()), "Exporting: 1 done");
}

#[test]
fn stale_cancel_is_harmless() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    let id = g.id();
    drop(g);
    let r = h.request("engine.execute", json!({"command": "activity.cancel", "params": {"id": id}}), T);
    assert_eq!(r["ok"], false, "an error result, not a panic: {r}");
    h.step();
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
    // the same through the ring's ✕ (clicked in the frame the task ended): no message in the status bar either
    h.app.ui.status = "Ready".into();
    crate::panels::activity::cancel(&mut h.app, id);
    h.step();
    assert_eq!(h.app.ui.status, "Ready");
    assert!(h.app.ui.toast.is_none(), "{:?}", h.app.ui.toast);
}

#[test]
fn quit_with_a_running_task_asks_and_quit_anyway_cancels() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "{:?}", h.app.quit_prompt);
    h.step();
    assert!(!has(&h, "button:quitRetry"));
    click(&mut h, "button:quitAnyway");
    assert!(g.is_cancelled() && h.quit_requested());
}

/// Files waiting for a running import or Synchronize Folder (issue #2779) make quitting ask, and
/// Quit Anyway gives them up instead of asking about them again and again.
#[test]
fn quit_anyway_gives_up_files_waiting_to_be_imported() {
    let dir = std::env::temp_dir().join(format!("lightcraft-quit-waiting-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..1000u32 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[(i % 251) as u8, (i / 251) as u8, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("{i}.png")), png).unwrap();
    }
    let mut h = demo();
    // the file waits behind an import that is still running
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    h.app.waiting_import.files = vec![dir.join("0.png").to_string_lossy().to_string()];
    wait_visible(&mut h);
    assert!(h.app.import.is_some() && !h.app.waiting_import.files.is_empty(), "still waiting");
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "{:?}", h.app.quit_prompt);
    h.step();
    assert!(h.app.import.is_some() && !h.app.waiting_import.files.is_empty(), "still waiting at the click");
    click(&mut h, "button:quitAnyway");
    assert!(h.app.quit_prompt.is_none(), "not asked again: {:?}", h.app.quit_prompt);
    assert!(h.quit_requested());
    assert!(h.app.waiting_import.files.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quit_cancel_keeps_the_task_running() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("import", "Importing", Cancel::Yes);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    click(&mut h, "button:quitCancel");
    assert!(!g.is_cancelled() && h.app.quit_prompt.is_none() && !h.app.quit_confirmed);
}

#[test]
fn cancelling_task_does_not_block_quit() {
    let mut h = activity_only();
    let g = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    h.app.session.activity.cancel(g.id()).unwrap();
    let _f = h.app.session.activity.start("faces", "Finding faces", Cancel::No);
    assert!(crate::panels::notices::may_close(&mut h.app));
}

/// A slow disk: every file takes `ms` to write (the UI must not wait for it).
fn slow_writer(ms: u64) -> crate::SharedWrite {
    std::sync::Arc::new(move |_: &str, _: &[u8]| {
        std::thread::sleep(Duration::from_millis(ms));
        Ok(())
    })
}

/// Export the first `n` photos in view through the Export dialog (small JPEGs, a made-up folder).
fn start_export(h: &mut Headless, n: usize) {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(n).map(|p| p.0).collect();
    assert_eq!(ids.len(), n, "the demo library has {n} photos");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), T);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    h.step();
    if let Some(crate::state::Dialog::Export { full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(64);
        *dir = "/lc-test-out".into();
    }
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn export_shows_a_row_and_stops_on_activity_cancel() {
    let mut h = demo();
    h.app.services.write_shared = Some(slow_writer(200));
    start_export(&mut h, 5);
    assert!(h.app.export.is_some(), "running in the background");
    let tasks = h.request("ui.inspect", json!({}), T)["result"]["activity"].clone();
    assert_eq!(tasks[0]["kind"], "export", "{tasks}");
    assert_eq!(tasks[0]["total"], 5, "{tasks}");
    let id = tasks[0]["id"].as_u64().unwrap();
    assert_eq!(h.request("engine.execute", json!({"command": "activity.cancel", "params": {"id": id}}), T)["ok"], true);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    assert!(h.app.last_export_result.as_ref().is_some_and(|r| r["cancelled"] == true), "{:?}", h.app.last_export_result);
    assert!(!has(&h, "button:exportCancel"), "the old window is gone");
}

#[test]
fn dead_export_worker_leaves_no_row() {
    let mut h = demo();
    h.app.services.write_shared = Some(std::sync::Arc::new(|_: &str, _: &[u8]| -> Result<(), String> { panic!("synthetic writer panic") }));
    start_export(&mut h, 2);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    assert!(h.app.session.activity.list().is_empty());
}

/// A folder of `n` stand-in JPEGs and an app whose file probe takes 100 ms each (a slow drive).
fn slow_import(tag: &str, n: usize) -> (Headless, std::path::PathBuf) {
    gated_import(tag, n, None)
}

/// Like `slow_import`, and while `gate` is false the probe holds every file after the first batch
/// (`batch_size()` files, which join the catalog together), so a test can act mid-import without
/// racing the 100 ms-per-file clock. The hold gives up after 60 s, so a failed test never leaves
/// the import thread spinning.
fn gated_import(tag: &str, n: usize, gate: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-activity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..n {
        std::fs::write(dir.join(format!("IMG_{i:03}.jpg")), format!("not really a jpeg {i}")).unwrap();
    }
    let mut s = lightcraft_engine::Session::new();
    s.media.file_probe = Some(std::sync::Arc::new(move |p: &str| {
        std::thread::sleep(Duration::from_millis(100));
        let index = p.rsplit_once("IMG_").and_then(|(_, n)| n.strip_suffix(".jpg")).and_then(|n| n.parse::<usize>().ok());
        if let (Some(gate), Some(index)) = (&gate, index)
            && index >= lightcraft_engine::import::batch_size()
        {
            let t0 = std::time::Instant::now();
            while !gate.load(std::sync::atomic::Ordering::Acquire) && t0.elapsed() < crate::headless::HANG {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(lightcraft_engine::media::ProbeInfo {
            width: 60,
            height: 40,
            format: "JPEG".into(),
            content_hash: Some(p.to_string()),
            ..Default::default()
        })
    }));
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, dir)
}

#[test]
fn import_cancelled_by_command_reports_cancelled() {
    let n = 40;
    let (mut h, dir) = slow_import("cancel", n);
    let undo0 = h.app.session.undo.len();
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.as_ref().is_some_and(|t| t.imported >= 2)));
    let tasks = h.app.session.activity.list();
    assert_eq!(tasks.first().map(|t| t.kind), Some("import"), "{tasks:?}");
    h.app.session.activity.cancel(tasks[0].id).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.starts_with("Import cancelled")), "{:?}", h.app.ui.toast);
    assert!(h.app.session.catalog.len() < n, "stopped part-way");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo chosen while an import runs stays the active one when the import ends: the import
/// selects its first photo only if nobody picked something else meanwhile (issue #1446).
#[test]
fn a_photo_chosen_during_an_import_stays_selected() {
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (mut h, dir) = gated_import("chosen", 20, Some(gate.clone()));
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.as_ref().is_some_and(|t| t.imported >= 2)));
    // the newest photo so far, never the import's first
    let chosen = h.app.session.catalog.photos().map(|p| p.id).max().expect("photos arrived");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [chosen.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // held at the gate until now, so the import cannot have ended however slowly the frames ran
    assert!(h.app.import.is_some(), "still importing");
    gate.store(true, std::sync::atomic::Ordering::Release);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.import.is_none()));
    assert_eq!(h.app.session.catalog.len(), 20, "all imported");
    assert_eq!(h.app.session.selection.active, Some(chosen));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scan_shows_a_row_and_cancel_closes_it() {
    let (mut h, dir) = slow_import("scan", 120);
    crate::import::open(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    h.step();
    let tasks = h.app.session.activity.list();
    assert_eq!(tasks.first().map(|t| t.kind), Some("scan"), "{tasks:?}");
    assert!(tasks[0].cancellable);
    h.app.session.activity.cancel(tasks[0].id).unwrap();
    // like the old Cancel: the scan is dropped at once, without waiting for the file being read
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.scan.is_none()));
    assert!(h.app.session.activity.list().is_empty());
    for _ in 0..3 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "no review opened");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library of three bracketed DNGs (−2, 0, +2 EV) on disk, all selected.
fn bracket(tag: &str) -> (Headless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-activity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    for (i, bytes) in lightcraft_merge::synth::bracket_dngs(1600, 1200, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, dir)
}

#[test]
fn final_merge_shows_a_row_and_cancels() {
    let (mut h, dir) = bracket("merge");
    let before = h.app.session.catalog.len();
    crate::merge::start_last(&mut h.app, "merge.hdr").unwrap();
    h.step();
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].unit), ("merge", "Merging", Unit::Percent));
    assert!(rows[0].cancellable);
    assert_eq!(rows[0].total, 1000);
    h.app.session.activity.cancel(rows[0].id).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    assert!(h.app.merge.last_result.is_none(), "nothing merged");
    assert_eq!(h.app.session.catalog.len(), before, "no photo added");
    assert!(h.app.session.activity.list().is_empty());
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert_eq!(toast, "HDR merge cancelled");
    let _ = std::fs::remove_dir_all(dir);
}

/// Merging other photos while the dialog is open ("with Last Settings", or the next set of an HDR batch) drops the
/// dialog's preview of the photos it had: the preview is kept while its options match, and the dialog went on
/// describing the old photos (their count and omitted files) for the new ones.
#[test]
fn merging_other_photos_drops_the_dialogs_preview() {
    let (mut h, dir) = bracket("merge-ids");
    let all = h.app.session.selected();
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    assert!(h.step_until(T, |h| h.app.merge.preview.is_some()), "the dialog previews the three photos");
    let ev = |h: &Headless| h.app.merge.preview.as_ref().and_then(|p| p.3["ev"].as_array().map(Vec::len));
    assert_eq!(ev(&h), Some(3));
    h.app.session.execute("library.select", &json!({"ids": &all[..2]})).unwrap();
    crate::merge::start_last(&mut h.app, "merge.hdr").unwrap();
    assert_eq!(h.app.merge.ids, all[..2].to_vec());
    assert!(h.app.merge.preview.is_none() && h.app.merge.preview_pixels.is_none(), "no preview of the three photos left");
    let rows = h.app.session.activity.list();
    let merging = rows.iter().find(|r| r.kind == "merge").map(|r| r.id).unwrap();
    h.app.session.activity.cancel(merging).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none() && h.app.merge.preview.is_some()));
    assert_eq!(ev(&h), Some(2), "the dialog previews the photos it now merges");
    let _ = std::fs::remove_dir_all(dir);
}

/// PR #2492 review: the final merge registers the full-size photos again, so it can leave out other photos than the
/// preview did. The completion names the final result's omitted files (to a screen reader too, announced where the
/// user is), waits for a dialog the user has open, and a panorama that left nothing out shows no list.
#[test]
fn a_finished_panorama_names_the_photos_it_left_out() {
    let mut h = demo();
    let ctx = h.view.ctx.clone();
    // the preview left out another photo than the final merge does
    let tex = ctx.load_texture("t", egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]), Default::default());
    let preview_info = json!({"used": [1, 3], "omitted": [{"id": 2, "path": "/photos/Preview-only.png"}]});
    h.app.merge.preview = Some((tex, [1, 1], crate::merge::MergeDialog::for_command("merge.panorama"), preview_info));
    // a dialog the user has open is not replaced
    h.app.ui.dialog = Some(crate::state::Dialog::About);
    let final_info = json!({"id": 9, "used": [1, 2], "omitted": [{"id": 3, "path": "/photos/Final-only.png"}]});
    crate::merge::finished(&mut h.app, &ctx, "Panorama", final_info);
    h.step();
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::About));
    h.app.ui.dialog = None;
    h.step();
    h.step();
    let painted = h.painted_text().join("\n");
    assert!(painted.contains("Final-only.png"), "the final omitted name is listed");
    assert!(!painted.contains("Preview-only.png"), "not the preview's");
    // what a screen reader gets: a dialog, the name, a polite live region, and a button to close it
    ctx.enable_accesskit();
    let raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, Vec::new());
    let app = &mut h.app;
    let mut out = ctx.run_ui(raw, |ui| {
        app.logic(ui.ctx());
        app.ui(ui);
    });
    let tree = out.platform_output.accesskit_update.take().expect("an accessibility tree");
    let nodes: Vec<_> = tree.nodes.iter().map(|(_, n)| n).collect();
    let named =
        |role: egui::accesskit::Role, text: &str| nodes.iter().any(|n| n.role() == role && n.label().or(n.value()).is_some_and(|l| l.contains(text)));
    let title = nodes.iter().find(|n| n.role() == egui::accesskit::Role::Dialog).and_then(|n| n.label()).expect("a dialog node");
    assert!(painted.contains(title), "the dialog is named by its visible title");
    assert!(named(egui::accesskit::Role::Label, "Final-only.png"));
    assert!(nodes.iter().any(|n| n.live() == Some(egui::accesskit::Live::Polite)), "the result is announced");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:dialogOk"), "it closes from a button");
    // a panorama that left nothing out: the message only
    h.app.ui.dialog = None;
    crate::merge::finished(&mut h.app, &ctx, "Panorama", json!({"id": 10, "used": [1, 2], "omitted": []}));
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    assert!(!h.painted_text().iter().any(|t| t.contains("Final-only.png")));
}

/// The merge dialog opens with the options of the last merge of its kind (per kind), and "with Last
/// Settings" uses them; a kind never merged opens with the defaults.
#[test]
fn merge_dialog_remembers_the_last_settings_per_kind() {
    let (mut h, dir) = bracket("merge-last");
    let opts = crate::merge::MergeDialog {
        align: false,
        deghost: "high".into(),
        auto_settings: false,
        ..crate::merge::MergeDialog::for_command("merge.hdr")
    };
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    h.app.ui.dialog = None;
    crate::merge::start_final(&mut h.app, &opts).unwrap();
    let row = h.app.session.activity.list()[0].id;
    h.app.session.activity.cancel(row).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    crate::merge::open(&mut h.app, "merge.hdr").unwrap();
    let Some(crate::state::Dialog::Merge { opts: shown }) = &h.app.ui.dialog else { panic!("no merge dialog") };
    assert_eq!(shown, &opts);
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    let Some(crate::state::Dialog::Merge { opts: shown }) = &h.app.ui.dialog else { panic!("no merge dialog") };
    assert_eq!(shown, &crate::merge::MergeDialog::for_command("merge.panorama"));
    h.app.ui.dialog = None;
    // older or hand-edited preferences: missing fields take their defaults, junk is ignored
    h.app.session.last_merge.insert("merge.panorama".into(), json!({"projection": "cylindrical", "command": "merge.hdr"}));
    h.app.session.last_merge.insert("merge.hdrPanorama".into(), json!("junk"));
    let pano = crate::merge::last_options(&h.app, "merge.panorama");
    assert_eq!((pano.command.as_str(), pano.projection.as_str(), pano.auto_crop), ("merge.panorama", "cylindrical", true));
    assert_eq!(crate::merge::last_options(&h.app, "merge.hdrPanorama"), crate::merge::MergeDialog::for_command("merge.hdrPanorama"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #2708: a preview that failed (a photo's file missing) is tried again when the dialog opens again; it used to
/// show neither a preview nor an error until an option changed.
#[test]
fn merge_dialog_retries_a_failed_preview_when_it_opens_again() {
    let (mut h, dir) = bracket("merge-retry");
    let (file, away) = (dir.join("IMG_1.dng"), dir.join("IMG_1.away"));
    std::fs::rename(&file, &away).unwrap();
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    h.step();
    assert!(h.step_until(SETTLE, |h| h.app.merge.preview_task.is_none()));
    assert!(h.app.merge.error.is_some(), "the preview failed");
    h.app.ui.dialog = None;
    h.step();
    // the file is back (a drive reconnected); the same photos and options again
    std::fs::rename(&away, &file).unwrap();
    crate::merge::open(&mut h.app, "merge.panorama").unwrap();
    h.step();
    assert!(
        h.app.merge.preview.is_some() || h.app.merge.preview_task.is_some() || h.app.merge.error.is_some(),
        "the dialog shows a preview, one being made, or why not"
    );
    assert!(h.step_until(SETTLE, |h| h.app.merge.preview_task.is_none()));
    assert!(h.app.merge.preview.is_some(), "{:?}", h.app.merge.error);
    h.app.ui.dialog = None;
    h.step();
    let _ = std::fs::remove_dir_all(dir);
}

/// HDR for Each Bracket Set runs the merges one after the other, each with its activity row; cancelling one stops the
/// rest.
#[test]
fn batch_merge_runs_each_set_in_turn() {
    let dir = std::env::temp_dir().join(format!("lc-activity-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::new();
    // one `bracket_dngs` call renders the procedural scene once for all nine inputs (three calls
    // would render it three times); the exposures stay different, or the import would take one
    // set for duplicates of another
    let evs = [-2.0, 0.0, 2.0, -1.5, 0.5, 2.5, -1.0, 1.0, 3.0];
    let sets = ["A", "A", "A", "B", "B", "B", "C", "C", "C"];
    for (i, (set, bytes)) in sets.into_iter().zip(lightcraft_merge::synth::bracket_dngs(1600, 1200, &evs).unwrap()).enumerate() {
        let p = dir.join(format!("{set}_{}.dng", i % 3));
        std::fs::write(&p, bytes).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut session = lightcraft_engine::Session::new().with_fs();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 9);
    for set in ids.chunks(3) {
        session.execute("stack.group", &json!({"ids": set})).unwrap();
    }
    session.execute("library.select", &json!({"ids": ids})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // the merge ordering does not need the grid's nine thumbnails; one Detail render is enough
    let r = h.request("ui.set", json!({"view": "detail", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(crate::headless::HANG), "the imported photos and the active preview settle");
    let r = crate::menus::run_ui_command(&mut h.app, "merge.hdrBatch", &json!({})).unwrap().unwrap();
    assert_eq!(r["sets"], 3);
    assert_eq!(h.app.merge.batch.len(), 2, "one running, two queued");
    let rows = h.app.session.activity.list();
    assert_eq!((rows.len(), rows.first().map(|r| r.kind)), (1, Some("merge")));
    // the first merge finishes and the second starts by itself
    assert!(h.step_until(SETTLE, |h| h.app.merge.batch.len() == 1 && h.app.merge.final_task.is_some()));
    assert_eq!(h.app.session.catalog.len(), 10);
    // cancelling the second drops the third
    let rows = h.app.session.activity.list();
    h.app.session.activity.cancel(rows[0].id).unwrap();
    assert!(h.step_until(T, |h| h.app.merge.final_task.is_none()));
    assert!(h.app.merge.batch.is_empty());
    assert_eq!(h.app.session.catalog.len(), 10, "nothing more merged");
    assert!(h.app.session.activity.list().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn find_missing_shows_an_indeterminate_row() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-activity-findmissing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // run directly, not through a request (which runs frames): the search of an empty folder is over at once, but its
    // result is applied between frames, and the row is there until then
    let r = crate::menus::run_ui_command(&mut h.app, "file.findMissing", &json!({"folder": dir.to_string_lossy()})).unwrap().unwrap();
    assert_eq!(r["background"], true, "{r}");
    let rows = h.app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].kind, rows[0].label.as_str()), ("findMissing", "Find Missing Photos"));
    assert_eq!((rows[0].total, rows[0].cancellable), (0, false), "indeterminate, no ✕");
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()));
    assert!(h.app.session.activity.list().is_empty(), "the row goes with the task");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn auto_import_listing_has_no_row() {
    let mut h = demo();
    let dir = std::env::temp_dir().join(format!("lc-activity-autoimport-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.import_defaults.auto_folder = Some(dir.to_string_lossy().to_string());
    // the watched folder is listed every few seconds, quietly
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.tasks.is_running("Auto Import")));
    assert!(h.app.session.activity.list().is_empty(), "{:?}", h.app.session.activity.list());
    h.app.session.import_defaults.auto_folder = None;
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn immediate_library_commands_and_auto_sync_show_completion() {
    let mut h = demo();
    assert!(h.app.run("library.clearPreviews", json!({})).is_ok());
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("✓ Discard Preview Cache"));

    assert_eq!(h.app.run("develop.autoSync", json!({"on": true})).unwrap()["on"], true);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Auto Sync: On"));

    assert_eq!(h.app.run("develop.autoSync", json!({"on": false})).unwrap()["on"], false);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Auto Sync: Off"));

    // This demo has no on-disk library to optimize. A failed command must not
    // report completion (or accidentally keep its preceding success toast).
    h.app.ui.toast = None;
    assert!(h.app.run("library.compact", json!({})).is_err());
    assert!(h.app.ui.toast.is_none());
}

/// Issues #198, #295: every task is listed by the one ring, one a person started (an export) as well as work the app
/// started by itself; the ring is gone when they end.
#[test]
fn the_ring_lists_every_task_and_goes_when_they_end() {
    let mut h = demo();
    let prep = h.app.session.activity.start_background("previews", "Preparing photos in the background", Cancel::Yes);
    prep.progress(24, 60);
    let export = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    wait_visible(&mut h);
    assert!(has(&h, "icon:activityRing"), "the ring shows");
    let ring = crate::panels::activity_ring::tasks(&h.app);
    assert_eq!(ring.iter().map(|t| t.kind).collect::<Vec<_>>(), ["previews", "export"], "the export is in the ring too");
    open_ring(&mut h);
    assert!(has(&h, &format!("activity:cancel:{}", export.id())), "its ✕ is in the ring's list");
    let inspect = h.request("ui.inspect", json!({}), T);
    let tasks = inspect["result"]["activity"].as_array().expect("activity");
    assert_eq!(tasks.len(), 2, "ui.inspect reports every task");
    assert_eq!(tasks.iter().filter(|t| t["background"] == true).count(), 1);
    drop((prep, export));
    h.step();
    h.step();
    assert!(!has(&h, "icon:activityRing"), "no ring once nothing runs");
}

/// Issue #276: AI model work for the photo being edited is listed by the ring, with what it is on.
#[test]
fn model_work_is_listed_by_the_ring_with_its_detail() {
    let mut h = demo();
    let parse = h.app.session.activity.start_background("parsing", "Finding people parts", Cancel::Flag(Default::default()));
    parse.detail("Sapiens2");
    wait_visible(&mut h);
    let ring = crate::panels::activity_ring::tasks(&h.app);
    assert_eq!(ring.iter().map(|t| t.kind).collect::<Vec<_>>(), ["parsing"]);
    assert!(crate::panels::activity_ring::line(&ring[0]).contains("Sapiens2"), "the ring names what the task is on");
    assert!(ring[0].cancellable, "its ✕ is in the ring's list");
}

#[test]
fn a_stopped_preview_build_reports_progress_and_failures() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::{Arc, atomic::Ordering};

    let mut h = activity_only();
    let ctx = h.view.ctx.clone();
    for (what, background, failed) in [("", false, 1), ("smart previews", false, 1), ("", true, 0)] {
        let mut build = PreviewBuild::default();
        build.total = 7;
        build.what = what;
        build.background = background;
        build.done.store(3, Ordering::Relaxed);
        build.failed.store(failed, Ordering::Relaxed);
        let build = Arc::new(build);
        h.app.session.preview_build = Some(build.clone());

        h.app.session.execute("library.cancelPreviews", &json!({})).unwrap();
        build.finished.store(true, Ordering::Release);
        h.app.tick_preview_builds(&ctx);

        let toast = h.app.ui.toast.take().expect("a stopped explicit build reports its progress").0;
        let label = if what.is_empty() { "previews" } else { what };
        assert!(toast.starts_with(&format!("Stopped ({label}): 3 photos processed")), "{toast}");
        assert_eq!(toast.contains("1 couldn't be rendered"), failed > 0);
    }
}

/// Given a preview build running and another waiting in line behind it, then the ring lists the running build only,
/// and the waiting one starts by itself, in a frame, when the build ahead of it ends.
#[test]
fn a_task_waiting_in_line_has_no_row_and_starts_when_the_lane_frees() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let build = std::sync::Arc::new(PreviewBuild::default());
    h.app.session.preview_build = Some(build.clone());
    let running = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    let queued = h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    let waiting = queued["queued"].as_u64().expect("it waits");
    assert_eq!(h.app.session.activity.list().len(), 2);
    wait_visible(&mut h);
    // (fork: the ring lists the tasks, `activity_ring::tasks`, where the official stack drew rows)
    let ring: Vec<u64> = crate::panels::activity_ring::tasks(&h.app).iter().map(|t| t.id).collect();
    assert!(ring.contains(&running.id()));
    assert!(!ring.contains(&waiting) && ring.len() == 1, "a waiting task is not in the ring");
    // the lane frees with no command asked: the frame loop starts it
    build.finished.store(true, Ordering::Release);
    drop(running);
    let t0 = std::time::Instant::now();
    while h.app.session.activity.list().iter().any(|t| t.id == waiting && t.label == "Building previews")
        && t0.elapsed() < crate::headless::test_wait(T)
    {
        h.step();
        let started = h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &build));
        if started {
            break;
        }
    }
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &build)), "the waiting build started");
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}

/// Given a build that ended and a build waiting behind it, when a command starts the waiting one before the frame that
/// announces the first, then the first one's end is still announced, and once.
#[test]
fn a_build_replaced_by_the_one_waiting_behind_it_is_still_announced() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let first = std::sync::Arc::new(PreviewBuild::default());
    first.done.store(2, Ordering::Relaxed);
    h.app.session.preview_build = Some(first.clone());
    let row = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    first.finished.store(true, Ordering::Release);
    drop(row);
    // a command in the same frame, before the app looks at the finished build
    h.app.session.execute("activity.list", &json!({})).unwrap();
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &first)), "the waiting build replaced it");
    h.step();
    assert!(first.reported.load(Ordering::Relaxed), "its end was announced");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("Previews ready for 2 photos"), "{toast}");
    assert!(h.app.session.take_unreported_builds().is_empty());
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}

/// Given a build that ended and a build waiting behind it, when the frame starts the waiting one, then the same frame
/// asks to be drawn again to see how it goes: nothing else repaints an idle window (the list is closed, or Full Screen
/// Preview hides it).
#[test]
fn the_frame_that_starts_a_waiting_build_asks_for_the_next_one() {
    use lightcraft_engine::cmd::previews::PreviewBuild;
    use std::sync::atomic::Ordering;

    let mut h = demo();
    let first = std::sync::Arc::new(PreviewBuild::default());
    h.app.session.preview_build = Some(first.clone());
    let row = h.app.session.activity.start("previews", "Building previews", Cancel::Yes);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    h.app.session.execute("library.buildPreviews", &json!({"ids": ids, "edge": 256, "queue": true})).unwrap();
    first.finished.store(true, Ordering::Release);
    drop(row);
    let ctx = egui::Context::default();
    // (a few empty passes let the context's own first-frame requests go by)
    for _ in 0..4 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }
    assert!(!ctx.has_requested_repaint(), "an idle context asks for nothing");
    h.app.tick_preview_builds(&ctx);
    assert!(h.app.session.preview_build.as_ref().is_some_and(|b| !std::sync::Arc::ptr_eq(b, &first)), "the waiting build started");
    assert!(ctx.has_requested_repaint(), "and the frame asked to look at it again");
    assert!(h.step_until(T, |h| h.app.session.activity.list().is_empty()), "the started build ends");
}
