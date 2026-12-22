//! The fork's tests of `activity.rs`.

use super::*;

/// a batch counts photos done and failed, estimates the time left from the time per photo,
/// folds its photos' rows under it, and leaves a summary when it ends.
#[test]
fn a_batch_counts_estimates_and_leaves_a_summary() {
    let a = Activity::default();
    let flag = Arc::new(AtomicBool::new(false));
    let b = a.start_batch("denoise", "AI Denoise", Cancel::Flag(flag.clone()));
    b.progress(0, 4);
    let t = a.list()[0].clone();
    assert!(t.batch && t.eta_ms.is_none() && t.failed == 0, "{t:?}");
    let child = b.child("denoise", "AI Denoise");
    assert_eq!(a.list()[1].parent, Some(b.id()));
    assert!(a.list()[1].cancellable, "a child shares the batch's cancel");
    std::thread::sleep(std::time::Duration::from_millis(20));
    b.item_done();
    std::thread::sleep(std::time::Duration::from_millis(20));
    b.handle().item_failed("IMG_2.CR3: the file is damaged");
    let t = a.list()[0].clone();
    assert_eq!((t.done, t.failed, t.total), (2, 1, 4));
    let eta = t.eta_ms.expect("an estimate once photos are done");
    assert!((5..60_000).contains(&eta), "{eta}");
    a.cancel(b.id()).unwrap();
    assert!(child.is_cancelled(), "cancelling the batch stops its photos");
    drop(child);
    drop(b);
    assert!(a.list().is_empty());
    let f = a.finished();
    assert_eq!(f.len(), 1);
    assert_eq!((f[0].done, f[0].failed, f[0].total, f[0].cancelled), (2, 1, 4, true));
    assert_eq!(f[0].reasons, vec!["IMG_2.CR3: the file is damaged".to_string()]);
    // a batch that did nothing leaves nothing; summaries are numbered
    drop(a.start_batch("export", "Exporting", Cancel::Yes));
    let e = a.start_batch("export", "Exporting", Cancel::Yes);
    e.progress(0, 1);
    e.item_done();
    e.item_done(); // more than the total said: it grows
    assert_eq!((a.list()[0].done, a.list()[0].total), (2, 2));
    drop(e);
    let f = a.finished();
    assert_eq!(f.len(), 2);
    assert!(f[1].seq > f[0].seq);
    assert_eq!(f[1].done, 2);
}

#[test]
fn a_child_of_a_batch_that_ended_is_a_row_of_its_own() {
    let a = Activity::default();
    let b = a.start_batch("ai", "Updating AI masks", Cancel::No);
    let id = b.id();
    drop(b);
    let c = a.start_child(id, "ai", "Analyzing photo for AI masks", Cancel::No);
    assert_eq!(a.list()[0].parent, None);
    drop(c);
    // the estimate is never absurd: total unknown, all done
    let b = a.start_batch("export", "E", Cancel::Yes);
    b.item_done();
    assert_eq!(a.list()[0].eta_ms, None, "total unknown");
    b.progress(1, 1);
    assert_eq!(a.list()[0].eta_ms, None, "all done");
    drop(b);
    // summaries are capped, and so are their reasons
    for _ in 0..(MAX_FINISHED + 5) {
        let g = a.start_batch("export", "E", Cancel::Yes);
        g.item_failed(&"x".repeat(500));
    }
    assert_eq!(a.finished().len(), MAX_FINISHED);
    assert_eq!(a.finished()[0].reasons[0].chars().count(), MAX_TEXT);
}

#[test]
fn a_background_task_is_flagged_and_a_task_a_person_started_is_not() {
    let a = Activity::default();
    let _prep = a.start_background("previews", "Preparing photos in the background", Cancel::Yes);
    let _export = a.start("export", "Exporting", Cancel::Yes);
    let flags: Vec<(&str, bool)> = a.list().iter().map(|t| (t.kind, t.background)).collect();
    assert_eq!(flags, vec![("previews", true), ("export", false)]);
    // a photo of a background batch is background too
    let parent = a.list()[0].id;
    let _kid = a.start_child(parent, "previews", "Preparing photos in the background", Cancel::No);
    assert!(a.list()[2].background && a.list()[2].parent == Some(parent));
}
