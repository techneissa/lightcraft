//! Assisted culling: score photos for focus and clipping, group similar shots taken close
//! together (bursts) and mark the sharpest of each group; optionally reject blurry ones and pick
//! each group's best, and stack each burst with its best photo on top. Scores are kept on the
//! photos (rules / smart albums: `sharpness`, `bestOfGroup`). Fork (`fork/ai-culling.md`): the faces' eyes too
//! (`eyesClosed`, `eyesOutOfFocus`), measured on worker threads in the app (`cull_run`).

use lightcraft_catalog::{Analysis, Flag, Op, PhotoId};
use serde_json::{Value, json};

use super::{CommandSpec, always, cmd};
use crate::{Result, Session};

/// The command's id.
pub(super) const C: &str = "photo.analyze";

/// Seconds between shots of the same burst at most (default of `burstGap`).
const BURST_GAP: f64 = 10.0;
/// Signature similarity for "the same scene" (default of `similarity`).
const SAME: f64 = 0.93;
/// The longest `burstGap` accepted: a day.
const MAX_GAP: f64 = 86_400.0;

/// A photo now hidden inside a collapsed stack must not stay the active one: its stack's top
/// takes over, and the rest of the selection stays selected.
pub(super) fn keep_active_shown(s: &mut Session) {
    let vis = s.visible_cloned();
    let vis_set: std::collections::HashSet<PhotoId> = vis.iter().copied().collect();
    if let Some(a) = s.selection.active
        && !vis_set.contains(&a)
        && let Some(st) = s.catalog.stack_of(a)
    {
        let top = vis.iter().copied().find(|p| st.photos.contains(p)).unwrap_or(st.top());
        s.selection.ids.retain(|id| vis_set.contains(id));
        if !s.selection.ids.contains(&top) {
            s.selection.ids.push(top);
        }
        s.selection.active = Some(top);
    }
}

/// Where `photo.moveToBurst` puts the photos.
#[derive(Clone, Copy, PartialEq)]
enum Dest {
    Burst(u32),
    New,
    Nowhere,
}

/// Arrange bursts by hand: `ids` go into a burst at `index` (0 = the pick), into a new burst, or
/// out of every burst. Every burst touched is then arranged by hand ([`Analysis::rank`]), so
/// culling run again keeps it. What marks a burst's pick follows its first photo: `best` (the
/// Best of Similar Shots rule), the Pick flag when culling's pick had it, and the top of the
/// burst's stack when the burst is stacked. One undo step.
fn move_to_burst(s: &mut Session, p: &Value) -> Result<Value> {
    use std::collections::{BTreeMap, HashMap};
    const C: &str = "photo.moveToBurst";
    let mut ids = s.targets(p)?;
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
    if ids.is_empty() {
        return Err(super::bad(C, "no photos"));
    }
    for id in &ids {
        match s.catalog.photo(*id) {
            Some(ph) if ph.deleted => return Err(super::bad(C, format!("“{}” is deleted", ph.file_name))),
            Some(ph) if ph.analysis.is_none() => {
                return Err(super::bad(C, format!("“{}” has no culling scores yet: run Assisted Culling on it first", ph.file_name)));
            }
            Some(_) => {}
            None => return Err(super::bad(C, format!("no photo {}", id.0))),
        }
    }
    let group = |s: &Session, id: PhotoId| s.catalog.photo(id).and_then(|p| p.analysis).and_then(|a| a.group);
    let index = s.catalog.burst_index();
    let into = match p.get("burst") {
        None => Dest::Burst(group(s, ids[0]).ok_or_else(|| super::bad(C, "the photo isn't in a burst: say which `burst` it goes to"))?),
        Some(Value::Null) => Dest::Nowhere,
        Some(Value::String(n)) if n == "new" => Dest::New,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if index.contains_key(&n) => Dest::Burst(n),
            Some(n) => return Err(super::bad(C, format!("there is no burst {n}"))),
            None => return Err(super::bad(C, "`burst` must be a burst number, \"new\" or null")),
        },
    };
    let at = match p.get("index") {
        None | Some(Value::Null) => usize::MAX,
        Some(v) => v.as_u64().map(|n| n as usize).ok_or_else(|| super::bad(C, "`index` must be a place in the burst: 0 (the pick), 1, …"))?,
    };
    // the bursts touched, before and after
    let target = match into {
        Dest::Burst(g) => Some(g),
        Dest::New => Some(s.catalog.next_burst_id()),
        Dest::Nowhere => None,
    };
    let mut old: BTreeMap<u32, Vec<PhotoId>> = BTreeMap::new();
    for g in ids.iter().filter_map(|id| group(s, *id)).chain(target) {
        old.entry(g).or_insert_with(|| index.get(&g).cloned().unwrap_or_default());
    }
    let mut new = old.clone();
    let moved: std::collections::HashSet<PhotoId> = ids.iter().copied().collect();
    for members in new.values_mut() {
        members.retain(|m| !moved.contains(m));
    }
    if let Some(g) = target {
        let members = new.entry(g).or_default();
        let at = at.min(members.len());
        members.splice(at..at, ids.iter().copied());
    }
    // each photo's burst, place and pick: a burst a move leaves with one photo is no burst (the
    // burst moved into stays one, so a new burst may start with one photo for more to join)
    let remains = |g: u32, members: &Vec<PhotoId>| members.len() >= 2 || (target == Some(g) && !members.is_empty());
    let mut placed: HashMap<PhotoId, (Option<u32>, u32, bool)> = ids.iter().map(|id| (*id, (None, 0, false))).collect();
    for (g, members) in &new {
        let stays = remains(*g, members);
        for (i, m) in members.iter().enumerate() {
            placed.insert(*m, if stays { (Some(*g), i as u32, i == 0) } else { (None, 0, false) });
        }
    }
    let mut ops = Vec::new();
    let mut by_id: Vec<_> = placed.iter().collect();
    by_id.sort_by_key(|(id, _)| **id);
    for (id, (g, rank, best)) in by_id {
        let Some(was) = s.catalog.photo(*id).and_then(|p| p.analysis) else { continue };
        let now = Analysis { group: *g, rank: Some(*rank), best: *best, ..was };
        if now != was {
            ops.push(Op::SetAnalysis { id: *id, analysis: Some(now) });
        }
    }
    // what the target burst holds now
    let members: Option<Vec<u64>> = target.and_then(|g| new.get(&g).filter(|m| remains(g, m))).map(|m| m.iter().map(|p| p.0).collect());
    let report = |changed: bool| json!({"burst": members.as_ref().and(target), "pick": members.as_ref().and_then(|m| m.first()), "photos": members, "changed": changed});
    if ops.is_empty() {
        return Ok(report(false));
    }
    // the Pick culling gave a burst's pick goes to its new pick
    let is_pick = |id: PhotoId| placed.get(&id).is_some_and(|p| p.2);
    let flag = |s: &Session, id: PhotoId| s.catalog.photo(id).map(|p| p.flag).unwrap_or_default();
    let mut flags: BTreeMap<PhotoId, Flag> = BTreeMap::new();
    for (g, before) in &old {
        let Some(old_pick) = before.iter().copied().find(|m| s.catalog.photo(*m).and_then(|p| p.analysis).is_some_and(|a| a.best)) else { continue };
        let new_pick = new.get(g).filter(|m| remains(*g, m)).and_then(|m| m.first()).copied();
        if flag(s, old_pick) != Flag::Pick || new_pick == Some(old_pick) {
            continue;
        }
        if !is_pick(old_pick) {
            flags.insert(old_pick, Flag::None);
        }
        // the new pick was chosen by hand: it takes the Pick even over a Reject
        if let Some(n) = new_pick {
            flags.insert(n, Flag::Pick);
        }
    }
    ops.extend(flags.into_iter().map(|(id, flag)| Op::SetFlag { id, flag }));
    // a stacked burst (a stack of exactly its photos, as culling stacks them) follows it: its stack
    // shrinks, grows or goes, in the burst's order. Shrinking first: a photo is in one stack at a time.
    let (mut shrink, mut grow) = (Vec::new(), Vec::new());
    let mut grows_target = false;
    let mut followed = std::collections::HashSet::new();
    for (g, before) in old.iter().filter(|(_, m)| m.len() >= 2) {
        let Some(st) = s.catalog.stack_of(before[0]).filter(|st| st.photos.len() == before.len() && before.iter().all(|m| st.photos.contains(m)))
        else {
            continue;
        };
        followed.insert(st.id);
        let after = new.get(g).filter(|m| m.len() >= 2);
        match after {
            None => shrink.push(Op::RemoveStack { id: st.id }),
            Some(after) if after == &st.photos => {}
            Some(after) => {
                let op = Op::SetStack { id: st.id, photos: after.clone(), collapsed: st.collapsed };
                if after.iter().all(|m| st.photos.contains(m)) {
                    shrink.push(op)
                } else {
                    grows_target = true;
                    grow.push(op)
                }
            }
        }
    }
    if grows_target {
        // photos joining a stacked burst leave any other stack they are in
        let strays: Vec<PhotoId> = ids.iter().copied().filter(|id| s.catalog.stack_of(*id).is_some_and(|st| !followed.contains(&st.id))).collect();
        shrink.extend(s.catalog.remove_from_stacks_ops(&strays));
    }
    let restacked = !shrink.is_empty() || !grow.is_empty();
    ops.extend(shrink);
    ops.extend(grow);
    let same = matches!(into, Dest::Burst(g) if ids.iter().all(|id| group(s, *id) == Some(g)));
    let label = match into {
        Dest::Burst(_) if same && at == 0 => "Choose Burst Pick",
        Dest::Burst(_) if same => "Rearrange Burst",
        Dest::Burst(_) => "Move to Burst",
        Dest::New => "New Burst",
        Dest::Nowhere => "Remove from Burst",
    };
    s.commit(label, Op::Batch { ops })?;
    if restacked {
        keep_active_shown(s);
    }
    Ok(report(true))
}

/// `burstGap` (seconds, 0..=a day) and `similarity` (0..=1) of `photo.analyze`, refused before
/// anything is measured when they are not numbers in range.
pub(super) fn burst_params(p: &Value) -> Result<(f64, f32)> {
    let num = |key: &str, d: f64, max: f64| -> Result<f64> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(d),
            Some(v) => match v.as_f64() {
                Some(x) if x.is_finite() && (0.0..=max).contains(&x) => Ok(x),
                _ => Err(super::bad(C, format!("`{key}` must be a number from 0 to {max}"))),
            },
        }
    };
    Ok((num("burstGap", BURST_GAP, MAX_GAP)?, num("similarity", SAME, 1.0)? as f32))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.findSimilar",
            "Find Similar Photos",
            ["Photo"],
            None,
            "{id?, similarity?: 0..1 (0.8), filter?: bool (true)} — photos that look like the active one (composition and tones), most similar first; filters the view to them (Clear Filters to go back) → {photos: [{id, similarity}]}. In the app the photos are read on a worker thread under an activity row: a control request is answered with this when the search ends, and from a menu the answer is {background: true, count}",
            super::similar::no_search_running,
            super::similar::run
        ),
        cmd!(
            "photo.analyze",
            "Assisted Culling",
            [],
            None,
            "{ids?, rejectBelow?: sharpness 0..100, pickBest?: bool, stackGroups?: bool (false), burstGap?: seconds 0..86400 (10), similarity?: 0..1 (0.93), resetBursts?: bool (false), eyes?: true | false | \"again\" (true)} — score the selected photos (else all in view) for focus (0..100) and clipping, group look-alike shots (signature similarity at least `similarity`) taken at most `burstGap` seconds apart and mark the best of each (the sharpest whose eyes are open and in focus); read the main faces' eyes (closed; eye focus 0..100, out of focus below 35) from the people parse when the photo has one, else from the face detector and face mesh (eyes measured before are kept unless `eyes` is \"again\"); optionally reject blurry photos, pick each group's best and, with `stackGroups`, stack each burst collapsed with its best photo on top (photos already in a stack stay put: the rest of a burst is stacked when two or more remain); photos with closed or soft eyes are only suggested for rejection. Photos whose burst was arranged by hand (`photo.moveToBurst`) keep their burst, place and pick and are only scored again, unless `resetBursts`; one undo step → {photos: [{id, sharpness, clipped, group, best, byHand, eyes?: {faces, main, closed, focus, outOfFocus}, faces?: [{rect, main, closed, focus, mesh, eyes: [{open}]}], eyesError?}], groups, kept, stacks, rejected, picked, failed, suggestReject: [{id, why: [eyesClosed | eyesOutOfFocus]}], eyes: {measured, fromParse, kept, failed, unavailable, meshEngine}}. In the app the photos are read on worker threads under an activity row: a control request is answered when the run ends, and from a menu the answer is {background: true, count}",
            super::cull_run::no_run_going,
            super::cull_run::run
        ),
        cmd!(
            "photo.moveToBurst",
            "Move to Burst",
            [],
            None,
            "{ids?, burst?: number | \"new\" | null (default: the first photo's burst), index?: place (0 = the pick; default last)} — arrange Assisted Culling's bursts by hand (Window → Bursts): the photos go into that burst at `index`, into a new burst, or (null) out of every burst; reordering within a burst is the same call. A burst left with one photo is no burst. The pick follows the first place: Best of Similar Shots, the Pick flag culling gave the old pick, and the top of the burst's stack. Every burst touched is kept as arranged when culling runs again (`photo.analyze` `resetBursts` forgets it). Photos must have been culled; one undo step → {burst, photos, pick, changed}",
            always,
            move_to_burst
        ),
    ]
}
