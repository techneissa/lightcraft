//! Tests of the fork's own code in the parent module.

use super::super::*;
use super::*;

// Given a zoom window kept at Fit for the next zoom (not drawn, #174), the idle trim waits longer, then runs
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_window_kept_at_fit_is_trimmed_after_a_longer_idle() {
    let ctx = egui::Context::default();
    let mut r = Renderer::default();
    let tex = ctx.load_texture("window", egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]), Default::default());
    r.textures.insert(
        Slot::Region,
        Tex {
            look: None,
            key: 1,
            photo: PhotoId(1),
            tex,
            native: None,
            size: [1, 1],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: None,
            slide_photo: None,
        },
    );
    let now = Instant::now();
    let short = now.checked_sub(IDLE_TRIM * 2).unwrap();
    r.idle = Some((short, IdleTrim::Pool));
    let _ = r.trim_when_idle(now);
    assert_eq!(r.idle_trims, 0, "not after the usual idle");
    r.stages.insert(Slot::Region, Arc::default());
    r.stages.insert(Slot::Main, Arc::default());
    let long = now.checked_sub(KEPT_WINDOW_IDLE_TRIM + IDLE_TRIM).unwrap();
    r.idle = Some((long, IdleTrim::Pool));
    let _ = r.trim_when_idle(now);
    assert_eq!(r.idle_trims, 1, "after the longer one");
    assert!(r.textures.contains_key(&Slot::Region), "the kept window stays");
    // (issue #402: a window's stages held every mask's alpha at full size until the next zoom)
    assert!(!r.stages.contains_key(&Slot::Region), "the window's stage caches go with it");
    assert!(r.stages.contains_key(&Slot::Main), "the loupe's own stay for the next edit");
    // an edit at Fit dropped the window's texture and kept its stages: it is still kept for the longer wait
    r.textures.remove(&Slot::Region);
    r.stages.insert(Slot::Region, Arc::default());
    r.idle = Some((short, IdleTrim::Pool));
    let _ = r.trim_when_idle(now);
    assert_eq!(r.idle_trims, 1, "a window kept as stages only is not trimmed after the usual idle");
    r.idle = Some((long, IdleTrim::Pool));
    let _ = r.trim_when_idle(now);
    assert!(!r.stages.contains_key(&Slot::Region), "its stages go after the longer one");
}

// Given the loupe closed, its stage cache (the open photo's views are never trimmed) is freed
// after a few seconds, not at once; open again, it is kept however long the idle spell was
#[test]
fn the_loupes_stage_cache_goes_when_the_loupe_has_been_closed_a_while() {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let mut r = Renderer::default();
    r.stages.insert(Slot::Main, Default::default());
    // frames with the loupe drawn in each
    for _ in 0..3 {
        r.frame += 1;
        assert_eq!(r.release_closed_loupe(t0), None);
        r.loupe_drawn();
    }
    // a frame after a long idle spell, loupe open: kept
    r.frame += 1;
    assert_eq!(r.release_closed_loupe(t0 + Duration::from_secs(600)), None);
    assert!(r.stages.contains_key(&Slot::Main));
    // the loupe is not drawn any more: the first such frame starts the wait
    r.frame += 1;
    assert_eq!(r.release_closed_loupe(t0), Some(LOUPE_RELEASE));
    r.frame += 1;
    assert!(r.release_closed_loupe(t0 + LOUPE_RELEASE / 2).is_some());
    assert!(r.stages.contains_key(&Slot::Main), "a quick trip to the grid and back stays warm");
    // back for a frame: the wait starts over
    r.loupe_drawn();
    r.frame += 1;
    assert_eq!(r.release_closed_loupe(t0 + LOUPE_RELEASE), None);
    r.frame += 1;
    r.release_closed_loupe(t0 + LOUPE_RELEASE);
    r.frame += 1;
    assert_eq!(r.release_closed_loupe(t0 + LOUPE_RELEASE * 3), None);
    assert!(!r.stages.contains_key(&Slot::Main), "closed for the wait: freed");
}

// Given a render pending in the pool, the window is woken when it finishes, and the timer behind
// it is only the slow safety net (it was a 60 Hz redraw for as long as anything was pending)
#[test]
fn a_finished_render_wakes_the_window_and_the_poll_is_slow() {
    let ctx = egui::Context::default();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    ctx.set_request_repaint_callback(move |_| {
        let _ = tx.send(());
    });
    let mut session = Session::new();
    let mut r = Renderer::default();
    r.poll(&ctx, &mut session);
    while rx.try_recv().is_ok() {}
    r.pending.insert(Slot::Main, (1, 100));
    r.pool.submit(
        Slot::Main,
        1,
        100,
        Box::new(|| {
            let result = RenderResult {
                slide_photo: None,
                request_id: 1,
                source_key: None,
                photo: PhotoId(1),
                level: lightcraft_engine::SourceLevel::Preview,
                key: 1,
                rendered: Err("unreadable".into()),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                mask_planes: None,
                changed: None,
            };
            Renderer::run_for(|| result, &None)
        }),
    );
    rx.recv_timeout(crate::headless::HANG).expect("a finished job wakes the window");
    assert!(r.pending_poll() >= std::time::Duration::from_millis(100), "{:?}", r.pending_poll());
    r.set_offload(Box::new(NoWork));
    assert!(r.pending_poll() <= std::time::Duration::from_millis(16), "an offload has no wake-up: polled per frame");
}

// Issue #227: given a prefetch that panics in the pool, its pending entry clears (it held background
// work while the loupe was open) and a later job on that slot runs
#[test]
fn a_panicking_job_clears_its_pending_entry_and_the_slot_runs_again() {
    let ctx = egui::Context::default();
    let mut session = Session::new();
    let mut r = Renderer::default();
    let slot = Slot::Prefetch(1);
    let result = |key: u64, id: u64| RenderResult {
        slide_photo: None,
        request_id: id,
        source_key: None,
        photo: PhotoId(1),
        level: lightcraft_engine::SourceLevel::Preview,
        key,
        rendered: Err("unreadable".into()),
        gpu_fallback: None,
        loaded: None,
        quick: None,
        display: None,
        frame: None,
        mask_planes: None,
        changed: None,
    };
    let run = |r: &mut Renderer, session: &mut Session, key: u64, id: u64, panics: bool| {
        r.requests.insert(slot, Requested { look: None, id, source: None });
        r.pending.insert(slot, (key, 1));
        let finished = result(key, id);
        let job: lightcraft_preview::pool::Job<Finished> = if panics {
            Box::new(|| panic!("a render job panics (expected in this test)"))
        } else {
            Box::new(move || Renderer::run_for(|| finished, &None))
        };
        r.pool.submit_or(slot, key, 1, job, Renderer::panicked(result(key, id)));
        let t0 = std::time::Instant::now();
        while r.pending.contains_key(&slot) && t0.elapsed() < crate::headless::HANG {
            r.poll(&ctx, session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    run(&mut r, &mut session, 1, 1, true);
    assert!(!r.pending.contains_key(&slot), "the panic cleared the pending entry");
    assert_eq!(r.prefetches_pending(), 0, "background work is no longer held");
    run(&mut r, &mut session, 2, 2, false);
    assert!(!r.pending.contains_key(&slot), "the slot's next job ran");
}

// Given loupe renders of both kinds, the draft's time and the full render's are kept apart
// (one number mixed them, so the 16 ms draft budget could not be checked)
#[test]
fn draft_and_full_loupe_renders_are_timed_apart() {
    let ctx = egui::Context::default();
    let mut session = Session::new();
    let mut r = Renderer::default();
    let job = |key: u64, id: u64, ms: u64| {
        let result = RenderResult {
            slide_photo: None,
            request_id: id,
            source_key: None,
            photo: PhotoId(1),
            level: lightcraft_engine::SourceLevel::Preview,
            key,
            rendered: Ok(lightcraft_pipeline::Rendered {
                image: lightcraft_raster::Rgba8::new(2, 2),
                histogram: Histogram::of_srgb8(&lightcraft_raster::Rgba8::new(2, 2)),
                deep: None,
            }),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            frame: None,
            mask_planes: None,
            changed: None,
        };
        Box::new(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            Renderer::run_for(|| result, &None)
        })
    };
    let mut run = |r: &mut Renderer, key: u64, id: u64, ms: u64| {
        r.requests.insert(Slot::Main, Requested { look: None, id, source: None });
        r.pending.insert(Slot::Main, (key, 100));
        r.pool.submit(Slot::Main, key, 100, job(key, id, ms));
        let t0 = std::time::Instant::now();
        while r.pending.contains_key(&Slot::Main) && t0.elapsed() < crate::headless::HANG {
            r.poll(&ctx, &mut session);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!r.pending.contains_key(&Slot::Main), "the render landed");
    };
    assert_eq!((r.last_draft_ms, r.last_full_ms), (None, None));
    r.draft_keys.insert(11);
    run(&mut r, 11, 1, 30);
    assert!(r.last_draft_ms.is_some(), "the draft's time is recorded");
    assert_eq!(r.last_full_ms, None, "a draft is not a full render");
    let draft = r.last_draft_ms;
    run(&mut r, 12, 2, 80);
    assert!(r.last_full_ms.is_some(), "the full render's time is recorded");
    assert_eq!(r.last_draft_ms, draft, "the draft's time stays its own");
    assert_eq!(r.last_main_ms, r.last_full_ms.unwrap_or(0.0), "lastRenderMs is whichever came last");
}

struct NoWork;

impl RenderOffload for NoWork {
    fn try_start(&mut self, _: Slot, job: RenderJob) -> Option<RenderJob> {
        Some(job)
    }
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        vec![]
    }
}
