//! Right-click person-parts menus (#500):
//!
//! 1. Right-click a person on the photo (in the Masking panel, once people are found): opens a context menu of that
//!    person's parts at the pointer, and the photo's own menu under "Photo ▸".
//! 2. Right-click the Subject or Object tile in the Masking panel: offers a "Part of a Person ▸" submenu with the
//!    same parts list.
//!
//! In both menus a plain click makes or selects that part's mask (via `selectPeople.pick`) and closes the menu;
//! ⌘-click adds or removes a part and keeps the menu open.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Align2, Rect, Sense, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, MaskShape};
use lightcraft_engine::select_people::grid::Selection;
use lightcraft_engine::select_people::parsing::{NormRect, Parsing, Part, Plane};
use lightcraft_engine::select_people::{Pick, current, mask_of, person_at, person_name};
use serde_json::{Value, json};

use super::super::detail::CanvasMap;
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::{PeoplePartPreview, RightPanel};
use crate::theme::Tokens;
use crate::widgets::{announce_selected, carrying, context_menu_close, register};

const ROW_H: f32 = 22.0;
const HEAD_H: f32 = 18.0;
const MIN_W: f32 = 176.0;
const DOT: f32 = 6.0;
/// Maximum long-edge resolution (pixels) of the live part-hover preview plane.
const PREVIEW_MAX_EDGE: usize = 512;

/// Which person the photo right-click menu opened for (kept across frames while the popup stays open).
#[derive(Clone, Copy, PartialEq, Eq)]
struct LoupeTarget {
    photo: PhotoId,
    person: usize,
}

fn loupe_target_id() -> egui::Id {
    egui::Id::unique("personPartsMenu-loupeTarget")
}

/// A part pick queued from a right-click menu before the photo's people were found: at most one, for the photo on
/// screen.
#[derive(Clone)]
struct PendingPick {
    photo: PhotoId,
    parts: Vec<Pick>,
    face: Option<usize>,
    how: &'static str,
}

fn pending_id() -> egui::Id {
    egui::Id::unique("personPartsMenu-pending")
}

/// The pick queued for `photo`, if any.
fn pending_for(ctx: &egui::Context, photo: PhotoId) -> Option<PendingPick> {
    ctx.data(|d| d.get_temp::<PendingPick>(pending_id())).filter(|p| p.photo == photo)
}

/// Run the pick queued for `photo` once its people are found; a pick queued for another photo is dropped (it was
/// asked for that photo, not for when it is next shown).
pub(crate) fn drain_pending(app: &mut LightcraftApp, ctx: &egui::Context, photo: PhotoId) {
    let Some(pending) = ctx.data(|d| d.get_temp::<PendingPick>(pending_id())) else { return };
    if pending.photo != photo {
        ctx.data_mut(|d| d.remove::<PendingPick>(pending_id()));
        return;
    }
    let st = app.session.people_of(photo);
    if st.ready.is_some() {
        ctx.data_mut(|d| d.remove::<PendingPick>(pending_id()));
        let ids: Vec<&str> = pending.parts.iter().map(|p| p.id()).collect();
        let face = pending.face.map_or(json!("all"), |k| json!(k));
        if let Err(e) = app.run("selectPeople.pick", json!({"parts": ids, "face": face, "how": pending.how})) {
            app.toast_error(ctx, e);
        }
    } else if let Some(e) = &st.error {
        ctx.data_mut(|d| d.remove::<PendingPick>(pending_id()));
        app.toast_error(ctx, crate::i18n::tr_format!("Select People: {e}", e = e));
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

/// The menu group part `p` starts, with its header (`""`: a divider only).
fn group(p: Pick) -> Option<&'static str> {
    match p {
        Pick::EntirePerson => Some("Person"),
        Pick::Hair => Some("Face"),
        Pick::Clothes => Some("Clothes"),
        Pick::Background => Some(""),
        _ => None,
    }
}

/// The active mask's Select People shape, if it has one.
fn active_part(app: &LightcraftApp, photo: PhotoId) -> Option<MaskShape> {
    let mid = app.session.active_mask?;
    let d = app.session.develop_of(photo)?;
    let m = d.masks.iter().find(|m| m.id == mid)?;
    m.components.iter().find(|c| matches!(c.shape, MaskShape::People { seg: Some(_), .. })).map(|c| c.shape.clone())
}

/// Toggle `clicked` in `current` (sorted, without repeats).
fn toggle_pick(current: &[Pick], clicked: Pick) -> Vec<Pick> {
    let mut out = current.to_vec();
    out.sort_unstable();
    out.dedup();
    match out.binary_search(&clicked) {
        Ok(i) => {
            out.remove(i);
        }
        Err(i) => out.insert(i, clicked),
    }
    out
}

/// Which face a parts menu targets.
#[derive(Clone, Copy)]
enum TargetFace {
    /// A specific person right-clicked on the photo.
    Person(usize),
    /// The active Select People mask's face (or everyone when none is active): the Subject / Object tile's submenu.
    ActiveOrAll,
}

/// Right-click a person on the photo in the Masking panel: opens that person's parts menu at the pointer, with the
/// photo's own menu under a Photo submenu. Returns `true` when the person menu owns the loupe's context popup.
pub(crate) fn loupe_menu(app: &mut LightcraftApp, resp: &egui::Response, photo: PhotoId, map: &CanvasMap, d: &DevelopSettings) -> bool {
    let resp = &crate::widgets::as_egui(resp);
    let ctx = resp.ctx.clone();
    if carrying(&ctx) {
        return false;
    }
    let popup_id = egui::Popup::default_response_id(resp);
    if resp.secondary_clicked() {
        let hit = if app.ui.right == RightPanel::Masking {
            app.session.people_of(photo).ready.and_then(|parsed| {
                let pos = resp.interact_pointer_pos()?;
                let norm = map.for_mask(true).norm(pos);
                let (u, v) = d.orientation.inverse().map(norm.x, norm.y, 1.0, 1.0);
                person_at(&parsed.parsing, u as f32, v as f32)
            })
        } else {
            None
        };
        ctx.data_mut(|data| match hit {
            Some(person) => {
                data.insert_temp(loupe_target_id(), LoupeTarget { photo, person });
            }
            None => data.remove::<LoupeTarget>(loupe_target_id()),
        });
    }

    let Some(target) = ctx.data(|data| data.get_temp::<LoupeTarget>(loupe_target_id())) else {
        return false;
    };
    if target.photo != photo || app.ui.right != RightPanel::Masking {
        ctx.data_mut(|data| data.remove::<LoupeTarget>(loupe_target_id()));
        return false;
    }
    let Some(parsed) = app.session.people_of(photo).ready else {
        ctx.data_mut(|data| data.remove::<LoupeTarget>(loupe_target_id()));
        return false;
    };
    let Some(person_data) = parsed.parsing.people.get(target.person) else {
        ctx.data_mut(|data| data.remove::<LoupeTarget>(loupe_target_id()));
        return false;
    };
    let header = person_name(person_data, target.person);

    let _ = egui::Popup::context_menu(resp).close_behavior(context_menu_close(resp, egui::PopupCloseBehavior::CloseOnClickOutside)).show(|ui| {
        let t = Tokens::get(ui.ctx());
        ui.label(egui::RichText::new(&header).font(t.semibold(11.5)).color(t.text));
        ui.separator();
        draw_parts(app, ui, photo, "personMenu", TargetFace::Person(target.person), None);
        // the photo's own menu stays one step away
        ui.separator();
        let sub = crate::widgets::menu_button(ui, crate::i18n::tr("Photo"), |ui| super::super::detail::photo_menu_items(app, ui, photo));
        register(ui, "personMenu:photoMenu", sub.response.rect);
        register(ui, "personMenu:photo", ui.min_rect());
    });
    if !egui::Popup::is_id_open(&ctx, popup_id) && !resp.secondary_clicked() {
        ctx.data_mut(|data| data.remove::<LoupeTarget>(loupe_target_id()));
        return false;
    }
    true
}

fn tile_popup_id(kind: &str) -> egui::Id {
    egui::Id::unique(("personPartsMenu-tilePopup", kind))
}

fn tile_sub_rect_id(kind: &str) -> egui::Id {
    egui::Id::unique(("personPartsMenu-tileSubRect", kind))
}

/// Right-click context menu on the Subject or Object tile: "Part of a Person ▸" submenu with the parts list.
pub(crate) fn tile_menu(app: &mut LightcraftApp, resp: &egui::Response, photo: PhotoId, kind: &str) {
    let resp = &crate::widgets::as_egui(resp);
    if resp.secondary_clicked() && carrying(&resp.ctx) {
        return;
    }
    let root_id = tile_popup_id(kind);
    let sub_rect_key = tile_sub_rect_id(kind);
    let prefix = format!("tileMenu:{kind}");
    // A click inside the submenu is outside the parent popup's rect; keep the parent open so ⌘-clicks inside the
    // submenu do not close it (plain clicks close both explicitly via `close_id`).
    let in_sub = resp
        .ctx
        .data(|d| d.get_temp::<Rect>(sub_rect_key))
        .is_some_and(|r| resp.ctx.input(|i| i.pointer.interact_pos().is_some_and(|p| r.contains(p))));
    let close = if in_sub { egui::PopupCloseBehavior::IgnoreClicks } else { egui::PopupCloseBehavior::CloseOnClickOutside };
    let mut sub_shown_rect: Option<Rect> = None;
    let shown = egui::Popup::context_menu(resp).id(root_id).close_behavior(context_menu_close(resp, close)).show(|ui| {
        let label = crate::i18n::tr("Part of a Person");
        let button = egui::Button::new(label).right_text("    ");
        let cfg = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (sub_resp, sub_inner) = egui::containers::menu::SubMenuButton::from_button(button).config(cfg).ui(ui, |ui| {
            draw_parts(app, ui, photo, &prefix, TargetFace::ActiveOrAll, Some(root_id));
        });
        if let Some(inner) = sub_inner {
            sub_shown_rect = Some(inner.response.rect);
        }
        register(ui, format!("{prefix}:personParts"), sub_resp.rect);
        let center = pos2(sub_resp.rect.right() - ui.spacing().button_padding.x - 8.0, sub_resp.rect.center().y);
        paint(ui.painter(), Rect::from_center_size(center, vec2(16.0, 16.0)), Icon::ChevronRight, ui.style().interact(&sub_resp).fg_stroke.color);
    });
    resp.ctx.data_mut(|d| match (shown.is_some(), sub_shown_rect) {
        (true, Some(r)) => {
            d.insert_temp(sub_rect_key, r);
        }
        _ => d.remove::<Rect>(sub_rect_key),
    });
}

/// Draw the grouped parts list inside a context popup or submenu. Plain click picks and closes; ⌘-click adds/removes
/// and leaves the menu open.
fn draw_parts(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, id_prefix: &str, target: TargetFace, close_root: Option<egui::Id>) {
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let font = t.font(11.5);
    // Start the photo's one-time people parse when the menu opens (no-op once ready, running, or failed),
    // so hovering a part previews it as soon as the parse finishes without starting a model run per hover.
    app.session.people_find(photo, false);
    let st = app.session.people_of(photo);
    if st.busy {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let ready = st.ready;
    let active = active_part(app, photo);
    let now = active.as_ref().and_then(|shape| current(shape, ready.as_deref()));
    let pending = pending_for(&ctx, photo);

    let (selected, shown_face, active_matches_target): (Vec<Pick>, Option<usize>, bool) = match target {
        TargetFace::Person(k) => match &now {
            Some((picks, Some(who), false)) if *who == k => (picks.clone(), Some(k), true),
            _ => (Vec::new(), Some(k), false),
        },
        TargetFace::ActiveOrAll => {
            if ready.is_none()
                && let Some(p) = &pending
            {
                (p.parts.clone(), p.face, false)
            } else if let Some((picks, who, everyone)) = &now {
                let face = if *everyone { None } else { who.filter(|&i| ready.as_ref().is_some_and(|p| i < p.parsing.people.len())) };
                (picks.clone(), face, true)
            } else {
                (Vec::new(), None, false)
            }
        }
    };

    let develop = app.session.develop_of(photo);
    let has_mask = |p: Pick| match (&ready, &develop) {
        (Some(parsed), Some(d)) => {
            let n = parsed.parsing.people.len();
            shown_face.is_none_or(|f| f < n) && mask_of(d, parsed, &[p], shown_face, None).is_some()
        }
        _ => false,
    };

    let widest = Pick::ALL
        .iter()
        .map(|p| ui.painter().layout_no_wrap(crate::i18n::tr(p.label()).to_string(), font.clone(), t.text).size().x)
        .fold(0.0f32, f32::max);
    let row_w = (widest + 56.0).max(MIN_W);
    let max_h = (ctx.content_rect().height() - 48.0).clamp(200.0, 620.0);

    let mut picked: Option<(Pick, bool)> = None;
    let mut hovered_part: Option<Pick> = None;
    let mut focused_part: Option<Pick> = None;
    egui::ScrollArea::vertical().max_height(max_h).auto_shrink([true, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        for (i, &p) in Pick::ALL.iter().enumerate() {
            if let Some(head) = group(p) {
                if i > 0 {
                    let (r, _) = ui.allocate_exact_size(vec2(row_w, 7.0), Sense::hover());
                    ui.painter().hline(r.x_range().shrink(6.0), r.center().y, egui::Stroke::new(1.0, t.divider));
                }
                if !head.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(row_w, HEAD_H), Sense::hover());
                    ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(head), t.semibold(10.5), t.text_dim);
                }
            }
            let (r, row) = ui.allocate_exact_size(vec2(row_w, ROW_H), Sense::click());
            register(ui, format!("{id_prefix}:part:{}", p.id()), r);
            let on = selected.contains(&p);
            announce_selected(&row, crate::i18n::tr(p.label()).to_string(), on);
            if row.hovered() {
                hovered_part = Some(p);
            }
            if row.has_focus() {
                focused_part = Some(p);
            }
            if row.hovered() || row.has_focus() {
                ui.painter().rect_filled(r, 4.0, t.hover);
            }
            if on {
                paint(ui.painter(), Rect::from_center_size(pos2(r.left() + 13.0, r.center().y), vec2(14.0, 14.0)), Icon::Check, t.accent);
            }
            let label = ui.painter().text(pos2(r.left() + 26.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(p.label()), font.clone(), t.text);
            if has_mask(p) {
                let dot = Rect::from_center_size(pos2(label.right() + 9.0, r.center().y), vec2(DOT, DOT));
                ui.painter().circle_filled(dot.center(), DOT / 2.0, t.accent);
                register(ui, format!("{id_prefix}:partMask:{}", p.id()), dot);
            }
            if row.on_hover_text(crate::i18n::tr("⌘-click to select several")).clicked() {
                let add = ui.input(|inp| inp.modifiers.command);
                picked = Some((p, add));
            }
        }
    });

    let closing = matches!(picked, Some((_, false)));
    if !closing && let Some(part) = hovered_part.or(focused_part) {
        app.ui.part_hover = Some(PeoplePartPreview { photo, person: shown_face, part });
    }

    if let Some((click_part, add)) = picked {
        let face_val = |f: Option<usize>| f.map_or(json!("all"), |k| json!(k));
        if !add {
            run_or_queue(app, &ctx, photo, vec![click_part], shown_face, "part", face_val(shown_face));
            ui.close();
            if let Some(root) = close_root {
                egui::Popup::close_id(&ctx, root);
            }
        } else {
            let next = toggle_pick(&selected, click_part);
            if !next.is_empty() {
                if active_matches_target && ready.is_some() {
                    run_or_queue(app, &ctx, photo, next, shown_face, "add", Value::Null);
                } else {
                    run_or_queue(app, &ctx, photo, next, shown_face, "part", face_val(shown_face));
                }
            }
        }
    }
}

/// Run `selectPeople.pick` immediately when people are ready, or start finding people and queue the pick.
fn run_or_queue(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    photo: PhotoId,
    parts: Vec<Pick>,
    face: Option<usize>,
    how: &'static str,
    face_param: Value,
) {
    if app.session.people_of(photo).ready.is_some() {
        let ids: Vec<&str> = parts.iter().map(|p| p.id()).collect();
        if let Err(e) = app.run("selectPeople.pick", json!({"parts": ids, "face": face_param, "how": how})) {
            app.toast_error(ctx, e);
        }
        return;
    }
    app.session.people_find(photo, true);
    ctx.data_mut(|d| d.insert_temp(pending_id(), PendingPick { photo, parts, face, how }));
}

/// Valid planes for one person, split vs non-split, with their bounding box for fast rejection.
struct PersonPlanes<'a> {
    bounds: NormRect,
    split: Vec<&'a Plane>,
    other: Vec<&'a Plane>,
}

fn collect_planes<'a>(parsing: &'a Parsing, people: &[usize], parts: &[Part]) -> Vec<PersonPlanes<'a>> {
    people
        .iter()
        .filter_map(|&k| {
            let person = parsing.people.get(k)?;
            let mut split = Vec::new();
            let mut other = Vec::new();
            let mut bounds: Option<NormRect> = None;
            for &part in parts {
                for pl in person.parts.get(&part).into_iter().flatten().filter(|pl| pl.is_valid()) {
                    bounds = Some(match bounds {
                        Some(b) => b.union(&pl.rect),
                        None => pl.rect,
                    });
                    if pl.split {
                        split.push(pl);
                    } else {
                        other.push(pl);
                    }
                }
            }
            Some(PersonPlanes { bounds: bounds?, split, other })
        })
        .collect()
}

/// Sample planes at parse coordinates `(u, v)`, matching `select_people::grid::fill_planes`:
/// split planes add across people (max within a person), non-split planes join by max.
fn sample_group(groups: &[PersonPlanes<'_>], u: f32, v: f32) -> f32 {
    let mut split_sum = 0.0f32;
    let mut other_max = 0.0f32;
    for g in groups {
        let b = &g.bounds;
        if u < b.x0 || u > b.x1 || v < b.y0 || v > b.y1 {
            continue;
        }
        if !g.split.is_empty() {
            let mut pmax = 0.0f32;
            for pl in &g.split {
                pmax = pmax.max(pl.sample(u, v));
            }
            split_sum = (split_sum + pmax).min(1.0);
        }
        for pl in &g.other {
            other_max = other_max.max(pl.sample(u, v));
        }
    }
    split_sum.max(other_max)
}

/// Compute the live hover-preview alpha plane for `photo` from its saved people parse, if a preview
/// is active and the parse is already ready. Returns `(signature, Some((w, h, alpha)))` when the
/// plane needs uploading, or `(signature, None)` when `existing_sig` already matches. Never starts
/// a model run or mutates develop settings / masks.
pub(crate) fn preview_plane(
    app: &mut LightcraftApp,
    photo: PhotoId,
    d: &DevelopSettings,
    frame: &lightcraft_pipeline::geometry::Frame,
    existing_sig: Option<u64>,
) -> Option<(u64, Option<(usize, usize, Vec<u8>)>)> {
    let preview = app.ui.people_part_preview.filter(|p| p.photo == photo)?;
    let parsed = app.session.people_of(photo).ready?;
    let aspect = frame.aspect().max(1e-3);
    let (w, h) = if aspect >= 1.0 {
        (PREVIEW_MAX_EDGE, ((PREVIEW_MAX_EDGE as f64 / aspect).round() as usize).max(1))
    } else {
        (((PREVIEW_MAX_EDGE as f64 * aspect).round() as usize).max(1), PREVIEW_MAX_EDGE)
    };
    let mut hasher = DefaultHasher::new();
    photo.0.hash(&mut hasher);
    (Arc::as_ptr(&parsed.parsing) as usize).hash(&mut hasher);
    preview.person.hash(&mut hasher);
    preview.part.hash(&mut hasher);
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    d.orientation.hash(&mut hasher);
    for c in frame.out_to_norm(w, h).0 {
        c.to_bits().hash(&mut hasher);
    }
    let warped = frame.for_mask(true).mask_warp().is_some();
    warped.hash(&mut hasher);
    if warped {
        app.session.settings_hash(photo).hash(&mut hasher);
    }
    let sig = hasher.finish();
    if existing_sig == Some(sig) {
        return Some((sig, None));
    }

    let sel = Selection::of(preview.person, &[preview.part]);
    let parsing = &parsed.parsing;
    let people: Vec<usize> = match sel.person {
        Some(k) if k < parsing.people.len() => vec![k],
        Some(_) => Vec::new(),
        None => (0..parsing.people.len()).collect(),
    };
    let part_groups = collect_planes(parsing, &people, &sel.parts);
    let body_groups = if sel.background { collect_planes(parsing, &people, &[Part::EntirePerson]) } else { Vec::new() };
    let mut alpha = vec![0u8; w.saturating_mul(h)];
    if !part_groups.is_empty() || sel.background {
        let mask_map = frame.for_mask(true).out_to_mask(w, h);
        let back = d.orientation.inverse();
        for y in 0..h {
            let py = y as f64 + 0.5;
            let row = y * w;
            for x in 0..w {
                let m = mask_map.apply(lightcraft_geom::Point::new(x as f64 + 0.5, py));
                let (u, v) = back.map(m.x, m.y, 1.0, 1.0);
                let (u, v) = (u as f32, v as f32);
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    continue;
                }
                let mut val = sample_group(&part_groups, u, v);
                if sel.background {
                    val = val.max(1.0 - sample_group(&body_groups, u, v));
                }
                if val > 0.0 {
                    alpha[row + x] = (val.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
    Some((sig, Some((w, h, alpha))))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use lightcraft_develop::MaskShape;
    use lightcraft_engine::select_people::parsing::{NormRect, Parsing, Part, Person, Plane};
    use serde_json::json;

    use crate::headless::Headless;
    use crate::state::RightPanel;
    use crate::{LightcraftApp, Services};

    const T: Duration = Duration::from_secs(20);

    fn person(x0: f32, x1: f32, name: Option<&str>) -> Person {
        let mut q = Person {
            face: Some(NormRect::new(x0 + 0.04, 0.12, x1 - 0.04, 0.35)),
            face_score: 0.9,
            person_id: name.map(str::to_string),
            bounds: Some(NormRect::new(x0, 0.1, x1, 0.92)),
            ..Person::default()
        };
        for (i, part) in Part::ALL.into_iter().enumerate() {
            let y = 0.05 + i as f32 * 0.042;
            let r = if part == Part::EntirePerson { NormRect::new(x0, 0.1, x1, 0.92) } else { NormRect::new(x0 + 0.02, y, x1 - 0.02, y + 0.035) };
            q.parts.insert(part, vec![Plane { rect: r, width: 8, height: 8, data: vec![1.0; 64], split: false }]);
        }
        q
    }

    fn setup(tag: &str) -> (Headless, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("lc-ui-person-parts-menu-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let session = lightcraft_engine::Session::with_demo();
        session.parsing.set_paths(Some(dir.join("models")), None, None);
        let people = vec![person(0.08, 0.36, Some("ann")), person(0.62, 0.90, Some("bob"))];
        let parse = Parsing { model_set: "segformer".into(), model_version: "1".into(), width: 2048, height: 1365, people };
        session.parsing.set_runner(Some(Arc::new(move |_, _, _, _, _| Ok(parse.clone()))));
        let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1280.0, 960.0], 1.0);
        assert_eq!(h.request("ui.set", json!({"view": "detail"}), T)["ok"], true);
        h.app.ui.right = RightPanel::Masking;
        let id = h.app.session.active().unwrap();
        h.app.session.people_find(id, true);
        let end = Instant::now() + crate::headless::HANG;
        while h.app.session.people_of(id).ready.is_none() {
            assert!(Instant::now() < end, "timed out waiting for fake people parse");
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        h.step();
        h.step();
        (h, dir)
    }

    fn rect_of(h: &mut Headless, id: &str) -> Option<[f64; 4]> {
        let r = h.request("ui.widgets", json!({"filter": id}), T);
        r["result"].as_array().into_iter().flatten().find(|w| w["id"] == id).and_then(|w| serde_json::from_value(w["rect"].clone()).ok())
    }

    fn pointer_click(h: &mut Headless, x: f32, y: f32, right: bool, cmd: bool) {
        let button = if right { "right" } else { "left" };
        let events = json!([
            {"kind": "move", "x": x, "y": y},
            {"kind": "down", "x": x, "y": y},
            {"kind": "up", "x": x, "y": y},
        ]);
        let r = h.request("ui.pointer", json!({"events": events, "screen": true, "button": button, "cmd": cmd}), T);
        assert_eq!(r["ok"], true, "pointer_click ({x},{y}) right={right} cmd={cmd}: {r}");
        h.step();
        h.step();
    }

    fn hover(h: &mut Headless, x: f32, y: f32) {
        let events = json!([{"kind": "move", "x": x, "y": y}]);
        let r = h.request("ui.pointer", json!({"events": events, "screen": true}), T);
        assert_eq!(r["ok"], true, "hover ({x},{y}): {r}");
        h.step();
        h.step();
    }

    fn click_widget(h: &mut Headless, id: &str, cmd: bool) {
        let r = rect_of(h, id).unwrap_or_else(|| panic!("widget {id} not found"));
        pointer_click(h, (r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32, false, cmd);
    }

    fn right_click_widget(h: &mut Headless, id: &str) {
        let r = h.request("ui.clickWidget", json!({"id": id, "button": "right"}), T);
        assert_eq!(r["ok"], true, "right click {id}: {r}");
        h.step();
        h.step();
    }

    fn active_parts(h: &Headless) -> Vec<String> {
        let id = h.app.session.active().unwrap();
        let mid = h.app.session.active_mask.expect("active mask");
        let d = h.app.session.develop_of(id).unwrap();
        let m = d.masks.iter().find(|m| m.id == mid).unwrap();
        match &m.components[0].shape {
            MaskShape::People { parts, .. } => parts.clone(),
            other => panic!("expected People shape, got {other:?}"),
        }
    }

    #[test]
    fn right_click_person_on_photo_picks_and_cmd_clicks_parts_while_staying_open() {
        let (mut h, dir) = setup("photo");
        let img = rect_of(&mut h, "canvas:image").expect("canvas:image");
        // Person 0 sits at x in 0.08..0.36, y in 0.1..0.92
        let px = (img[0] + img[2] * 0.22) as f32;
        let py = (img[1] + img[3] * 0.50) as f32;
        pointer_click(&mut h, px, py, true, false);

        // New parts are listed in the photo context menu
        for part in ["neck", "arms", "legs"] {
            assert!(rect_of(&mut h, &format!("personMenu:part:{part}")).is_some(), "missing {part} in photo menu");
        }
        assert!(rect_of(&mut h, "personMenu:photoMenu").is_some(), "the photo's own menu is a submenu of the person menu");

        // ⌘-click Neck, then ⌘-click Legs: menu stays open and both join the same mask
        click_widget(&mut h, "personMenu:part:neck", true);
        assert!(rect_of(&mut h, "personMenu:part:legs").is_some(), "photo menu stayed open after ⌘-click");
        assert_eq!(active_parts(&h), ["neck"]);

        click_widget(&mut h, "personMenu:part:legs", true);
        assert!(rect_of(&mut h, "personMenu:part:legs").is_some(), "photo menu still open after second ⌘-click");
        assert_eq!(active_parts(&h), ["neck", "legs"]);

        // ⌘-click Neck again removes it while menu stays open
        click_widget(&mut h, "personMenu:part:neck", true);
        assert!(rect_of(&mut h, "personMenu:part:legs").is_some(), "photo menu stayed open after removing part");
        assert_eq!(active_parts(&h), ["legs"]);

        // Plain click closes the menu and selects/creates Arms
        click_widget(&mut h, "personMenu:part:arms", false);
        assert!(rect_of(&mut h, "personMenu:part:arms").is_none(), "plain click closed photo menu");
        assert_eq!(active_parts(&h), ["arms"]);

        // Right-clicking empty background (x = 0.50, between Ann and Bob) does NOT open personMenu
        let bg_x = (img[0] + img[2] * 0.50) as f32;
        pointer_click(&mut h, bg_x, py, true, false);
        assert!(rect_of(&mut h, "personMenu:part:hair").is_none(), "background right-click opens normal menu, not person parts");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn right_click_subject_and_object_tiles_offer_part_of_a_person_with_cmd_click() {
        for tile in ["subject", "object"] {
            let (mut h, dir) = setup(tile);
            right_click_widget(&mut h, &format!("maskNew:{tile}"));
            let sub = rect_of(&mut h, &format!("tileMenu:{tile}:personParts")).unwrap_or_else(|| panic!("{tile} tile menu missing Part of a Person"));
            hover(&mut h, (sub[0] + sub[2] / 2.0) as f32, (sub[1] + sub[3] / 2.0) as f32);

            // Submenu lists the new parts
            for part in ["neck", "arms", "legs"] {
                assert!(rect_of(&mut h, &format!("tileMenu:{tile}:part:{part}")).is_some(), "{tile} submenu missing {part}");
            }

            // ⌘-click Legs then Arms: menu stays open and combines them
            click_widget(&mut h, &format!("tileMenu:{tile}:part:legs"), true);
            assert!(rect_of(&mut h, &format!("tileMenu:{tile}:part:arms")).is_some(), "{tile} submenu stayed open after ⌘-click");
            assert_eq!(active_parts(&h), ["legs"]);

            click_widget(&mut h, &format!("tileMenu:{tile}:part:arms"), true);
            assert!(rect_of(&mut h, &format!("tileMenu:{tile}:part:arms")).is_some(), "{tile} submenu still open after second ⌘-click");
            assert_eq!(active_parts(&h), ["arms", "legs"]);

            // Plain click picks Neck and closes both submenu and parent context menu
            click_widget(&mut h, &format!("tileMenu:{tile}:part:neck"), false);
            assert!(rect_of(&mut h, &format!("tileMenu:{tile}:part:neck")).is_none(), "plain click closed submenu");
            assert!(rect_of(&mut h, &format!("tileMenu:{tile}:personParts")).is_none(), "plain click closed tile context menu");
            assert_eq!(active_parts(&h), ["neck"]);

            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn wait_for_main_render(h: &mut Headless, id: lightcraft_catalog::PhotoId) -> u64 {
        let end = Instant::now() + crate::headless::HANG;
        loop {
            if let Some(tex) = h.app.renderer.textures.get(&crate::render::Slot::Main).filter(|t| t.photo == id) {
                return tex.key;
            }
            assert!(Instant::now() < end, "timed out waiting for main loupe render");
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn preview_halves(h: &Headless) -> (u8, u8) {
        let planes = h.app.renderer.tints.preview_planes().expect("preview plane built");
        let alpha = planes.plane(0).expect("preview alpha");
        let half = planes.width / 2;
        let left_max = (0..planes.height).flat_map(|y| (0..half).map(move |x| alpha[y * planes.width + x])).max().unwrap_or(0);
        let right_max = (0..planes.height).flat_map(|y| (half..planes.width).map(move |x| alpha[y * planes.width + x])).max().unwrap_or(0);
        (left_max, right_max)
    }

    fn assert_no_edits(h: &Headless, id: lightcraft_catalog::PhotoId, initial_dev: &lightcraft_develop::DevelopSettings) {
        assert_eq!(h.app.session.develop_of(id).map(|d| d.masks.len()).unwrap_or(0), 0, "hover preview must not add a mask");
        assert!(h.app.session.undo.is_empty(), "hover preview must not add an undo step");
        assert_eq!(h.app.session.develop_of(id).unwrap().as_ref(), initial_dev, "hover preview must not edit develop settings");
    }

    #[test]
    fn hovering_or_previewing_a_part_shows_overlay_without_creating_mask_or_undo() {
        let (mut h, dir) = setup("hover-preview");
        let id = h.app.session.active().unwrap();
        let main_key = wait_for_main_render(&mut h, id);
        let initial_dev = h.app.session.develop_of(id).unwrap().as_ref().clone();
        assert_no_edits(&h, id, &initial_dev);
        assert!(!h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key));

        // 1. Photo right-click menu on Ann (person 0, left side x in 0.08..0.36): hover Hair
        let img = rect_of(&mut h, "canvas:image").expect("canvas:image");
        pointer_click(&mut h, (img[0] + img[2] * 0.22) as f32, (img[1] + img[3] * 0.25) as f32, true, false);
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "personMenu:part:hair"}), T)["ok"], true);
        h.step();
        h.step();
        assert_eq!(
            h.app.ui.people_part_preview,
            Some(crate::state::PeoplePartPreview { photo: id, person: Some(0), part: lightcraft_engine::select_people::Pick::Hair }),
            "hovering Hair previews person 0's hair"
        );
        assert!(h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key), "overlay tint is drawn while hovering");
        let (left_max, right_max) = preview_halves(&h);
        assert!(left_max > 128 && right_max == 0, "only person 0 (left) is tinted: left={left_max} right={right_max}");
        assert_no_edits(&h, id, &initial_dev);

        // Moving pointer off the menu clears the preview
        hover(&mut h, (img[0] + 10.0) as f32, (img[1] + 10.0) as f32);
        assert_eq!(h.app.ui.people_part_preview, None, "moving off the row clears preview");
        assert!(!h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key), "overlay tint is cleared");

        // 2. Subject tile "Part of a Person" submenu: hover Neck, then close menu
        right_click_widget(&mut h, "maskNew:subject");
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "tileMenu:subject:personParts"}), T)["ok"], true);
        h.step();
        h.step();
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "tileMenu:subject:part:neck"}), T)["ok"], true);
        h.step();
        h.step();
        assert_eq!(
            h.app.ui.people_part_preview,
            Some(crate::state::PeoplePartPreview { photo: id, person: None, part: lightcraft_engine::select_people::Pick::Neck }),
            "hovering Neck in tile menu previews Neck"
        );
        assert!(h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key), "tile menu hover draws preview tint");
        assert_no_edits(&h, id, &initial_dev);
        // Click outside to close the menu: clears preview
        pointer_click(&mut h, (img[0] + 10.0) as f32, (img[1] + 10.0) as f32, false, false);
        assert_eq!(h.app.ui.people_part_preview, None, "closing the menu clears preview");
        assert!(!h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key));

        // 3. Automation command `selectPeople.preview` sets and clears without masks or undo
        let r = h.request("engine.execute", json!({"command": "selectPeople.preview", "params": {"part": "lips", "person": 1}}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["ready"], true, "{r}");
        h.step();
        h.step();
        assert!(h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key), "command sets preview tint");
        let (left_max, right_max) = preview_halves(&h);
        assert!(left_max == 0 && right_max > 128, "only person 1 (right) is tinted: left={left_max} right={right_max}");
        assert_no_edits(&h, id, &initial_dev);

        let r = h.request("engine.execute", json!({"command": "selectPeople.preview", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!(h.app.ui.people_part_preview, None);
        assert!(!h.app.renderer.tints.drawn(crate::render::Slot::Main, id, main_key), "clearing command removes preview tint");

        let _ = std::fs::remove_dir_all(dir);
    }
}
