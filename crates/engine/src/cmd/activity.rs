//! `activity.list` / `activity.cancel`: the background tasks in flight (see [`crate::activity`]).

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::prep::PREP_STOP_WARNING;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "activity.list",
            "Background Tasks",
            [],
            None,
            "{} → {tasks: [{id, kind, label, done, total, unit: count|bytes|percent, detail, cancellable, cancelling, ageMs, parent?, batch, failed, background, etaMs?, waiting, place, lane}], finished: [{id, seq, kind, label, done, failed, total, cancelled, reasons, seconds}]} — the long-running tasks in flight (imports, exports, preview builds, downloads, the face scan…), oldest first, then those waiting in line for a task of their lane (waiting: true, place: 1 = next in its lane, lane: previews; done and total 0); total 0 = not known yet. `background: true` marks work the app started by itself to get photos ready (preview preparation, the face scan, reading focus points, the full-size view): the desktop app shows those as the ring in the top bar and not in the activity stack, and every other task as a row. A batch (AI Denoise, AI masks, export, Remove Dust on many photos) is one row with `batch: true`, the photos done and `failed`, and `etaMs` (time left, from the time per photo so far); its per-photo rows name it as `parent`. `finished`: what the last batches did when they ended (newest last)",
            always,
            |s, _| Ok(json!({"tasks": s.activity.list(), "finished": s.activity.finished()}))
        ),
        cmd!(
            "activity.cancel",
            "Cancel Background Task",
            [],
            None,
            "{id} | {all: true} → {cancelled: n, warnings?} — ask a task (or every cancellable task) to stop; it stops at its next file or photo (a preview build also stops between a photo's own previews). A task waiting in line is taken out of it and never runs; all also empties the line. An unknown id (it may have just finished) or a task that can't be cancelled is an error. If a stop could not be saved, background preparation may resume when the library reopens",
            always,
            |s, p| {
                const C: &str = "activity.cancel";
                let (cancelled, warned) = if p.get("all").and_then(Value::as_bool) == Some(true) {
                    let cancelled = s.activity.cancel_all();
                    let stop_failed_to_save = s.record_prep_cancellation().is_some();
                    (cancelled, cancelled > 0 && stop_failed_to_save)
                } else {
                    let id = p.get("id").and_then(Value::as_u64).ok_or_else(|| bad(C, "id or all"))?;
                    s.activity.cancel(id).map_err(|e| bad(C, e))?;
                    (1, s.record_prep_cancellation() == Some(id))
                };
                let mut result = json!({"cancelled": cancelled});
                if warned {
                    result["warnings"] = json!([PREP_STOP_WARNING]);
                }
                Ok(result)
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;
    use crate::activity::Cancel;

    #[test]
    fn list_and_cancel_through_execute() {
        let mut s = Session::new();
        let g = s.activity.start("export", "Exporting", Cancel::Yes);
        let r = s.execute("activity.list", &json!({})).unwrap();
        assert_eq!(r["tasks"][0]["kind"], "export");
        assert_eq!(r["tasks"][0]["cancellable"], true);
        let r = s.execute("activity.cancel", &json!({"id": g.id()})).unwrap();
        assert_eq!(r["cancelled"], 1);
        assert!(g.is_cancelled());
    }

    #[test]
    fn list_marks_the_background_tasks() {
        let mut s = Session::new();
        let _prep = s.activity.start_background("faces", "Finding faces", Cancel::No);
        let _export = s.activity.start("export", "Exporting", Cancel::Yes);
        let r = s.execute("activity.list", &json!({})).unwrap();
        assert_eq!(r["tasks"][0]["background"], true);
        assert_eq!(r["tasks"][1]["background"], false);
    }

    #[test]
    fn cancel_all_and_errors() {
        let mut s = Session::new();
        let (_a, _b) = (s.activity.start("export", "E", Cancel::Yes), s.activity.start("faces", "F", Cancel::No));
        assert_eq!(s.execute("activity.cancel", &json!({"all": true})).unwrap()["cancelled"], 1);
        assert!(s.execute("activity.cancel", &json!({"id": 999})).is_err());
        assert!(s.execute("activity.cancel", &json!({})).is_err());
    }
}
