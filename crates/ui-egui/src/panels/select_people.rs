//! Fork feature (`fork/select-people.md`): Select People masks in the Masking panel.
//!
//! - The People tile of Create New Mask adds an Entire Person mask of everyone and opens the picker; a line under
//!   the tiles says what is going on. The open picker is not saved: another tile or another mask closes it.
//! - The people picker (`panels/detail/people_picker.rs`) on the photo, at the image view's top-right corner,
//!   while the People tile has it open or a Select People mask is selected: "All" and a round chip per person,
//!   then the parts (Entire Person, Entire Face, Facial Skin… Background). A plain click picks one part, ⌘-click
//!   adds or removes one to the selected mask; a face chip picks whose. A plain click makes a mask of its own for
//!   that part (or selects the one that has it), so each pick keeps its own edits; a mask nobody edited yet is
//!   changed instead. Folded or open is kept in the saved `openFlyouts` ([`FOLDED`]).
//! - A photo's people are found once, on a worker thread (the parse's activity row); a mask asked for before then
//!   is made when they are found.

use std::sync::Arc;

use egui::Rect;
use lightcraft_catalog::PhotoId;
use lightcraft_develop::MaskShape;
use lightcraft_engine::select_people::{Parsed, PeopleState, Pick, current, mask_of, person_name};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::panels::detail::people_picker::{self, FaceChip, PartItem, Picker};
use crate::state::{RightPanel, ToolOverlay};
use crate::theme::Tokens;

/// The id in `openFlyouts` that keeps the picker folded (absent: open, the default).
pub(crate) const FOLDED: &str = "selectPeople.folded";

/// The People tile opened the picker: the mask that was selected then.
#[derive(Clone, Copy)]
struct Opened(Option<u32>);

fn opened_id() -> egui::Id {
    egui::Id::unique("selectPeople-opened")
}

/// Whether the picker the People tile opened is still open. Selecting another mask, one without a Select People part,
/// closes it.
fn is_open(app: &LightcraftApp, ctx: &egui::Context, photo: PhotoId) -> bool {
    let Some(Opened(then)) = ctx.data(|d| d.get_temp::<Opened>(opened_id())) else { return false };
    let now = app.session.active_mask;
    if now.is_some() && now != then && active_part(app, photo).is_none() {
        close(ctx);
        return false;
    }
    true
}

/// Close the picker the People tile opened (another Create New Mask tile was clicked).
pub(crate) fn close(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Opened>(opened_id()));
}

/// The People tile: open the picker and add an Entire Person mask of everyone (of the face picked last).
pub(crate) fn open(app: &mut LightcraftApp, ctx: &egui::Context, photo: PhotoId) {
    ctx.data_mut(|d| d.insert_temp(opened_id(), Opened(app.session.active_mask)));
    let face = ctx.data(|d| d.get_temp::<usize>(face_id(photo)));
    add(app, ctx, photo, json!({"parts": ["entirePerson"], "face": face}));
}

/// A mask asked for before the photo's people were found: its `selectPeople.add` parameters, one per photo (made
/// when the people are found and the photo is shown, also after showing another photo meanwhile).
#[derive(Clone)]
struct Pending(Value);

fn pending_id(photo: PhotoId) -> egui::Id {
    egui::Id::unique(("selectPeople-pending", photo.0))
}

/// The photo whose people the picker asked for since the Masking panel last opened on it.
fn asked_id() -> egui::Id {
    egui::Id::unique("selectPeople-asked")
}

/// The face picked while no Select People mask is selected (for the next new mask), per photo.
fn face_id(photo: PhotoId) -> egui::Id {
    egui::Id::unique(("selectPeople-face", photo.0))
}

/// Add a Select People mask of `params` now, or once the photo's people are found.
fn add(app: &mut LightcraftApp, ctx: &egui::Context, photo: PhotoId, params: Value) {
    if app.session.people_of(photo).ready.is_some() {
        if let Err(e) = app.run("selectPeople.add", params) {
            app.toast_error(ctx, e);
        }
        return;
    }
    app.session.people_find(photo, true);
    ctx.data_mut(|d| d.insert_temp(pending_id(photo), Pending(params)));
}

/// The line under the Create New Mask tiles while the People tile has the picker open.
pub(crate) fn status_line(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId) {
    if !is_open(app, ui.ctx(), photo) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.add_space(4.0);
    let st = app.session.people_of(photo);
    let line = match (&st.ready, &st.error) {
        _ if st.busy => "Finding people…".to_string(),
        (Some(p), _) if p.parsing.people.is_empty() => "No people found in this photo".into(),
        (Some(_), _) => "Pick parts on the photo · ⌘-click adds more".into(),
        (None, Some(e)) => e.clone(),
        (None, None) => String::new(),
    };
    ui.horizontal_wrapped(|ui| {
        if st.busy {
            crate::progress::spinner(ui, 14.0);
        }
        ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(&line)).color(t.text_dim).size(11.5)).wrap());
    });
    if st.error.as_deref().is_some_and(|e| e.contains("not downloaded"))
        && crate::widgets::text_button(ui, "selectPeopleModels", "Settings…", false).clicked()
    {
        let _ = app.run("app.settings", json!({"tab": "faces"}));
    }
}

/// The selected mask's Select People part, if it has one: (the mask's id, its shape).
fn active_part(app: &LightcraftApp, photo: PhotoId) -> Option<(u32, MaskShape)> {
    let mid = app.session.active_mask?;
    let d = app.session.develop_of(photo)?;
    let m = d.masks.iter().find(|m| m.id == mid)?;
    let c = m.components.iter().find(|c| matches!(c.shape, MaskShape::People { seg: Some(_), .. }))?;
    Some((mid, c.shape.clone()))
}

/// The textures of the photo's people's face thumbnails, made once per parse. One set is kept: the photo shown.
fn thumbs(ctx: &egui::Context, photo: PhotoId, parsed: &Arc<Parsed>) -> Arc<Vec<egui::TextureHandle>> {
    type Kept = (PhotoId, usize, Arc<Vec<egui::TextureHandle>>);
    let id = egui::Id::unique("selectPeopleThumbs");
    let made = Arc::as_ptr(parsed) as usize;
    if let Some((p, m, t)) = ctx.data(|d| d.get_temp::<Kept>(id))
        && p == photo
        && m == made
    {
        return t;
    }
    let textures: Vec<egui::TextureHandle> = parsed
        .thumbs
        .iter()
        .enumerate()
        .map(|(i, img)| {
            let bytes: Vec<u8> = img.data.iter().flatten().copied().collect();
            let image = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &bytes);
            ctx.load_texture(format!("select-people-{}-{i}", photo.0), image, egui::TextureOptions::LINEAR)
        })
        .collect();
    let textures = Arc::new(textures);
    // (the set kept before is dropped here, and its textures with it)
    ctx.data_mut(|d| d.insert_temp::<Kept>(id, (photo, made, textures.clone())));
    textures
}

/// The face chip the picker shows picked and the line under the faces, for photo people `st` and the selected Select
/// People part's (person, everyone's) when one is selected (else the face picked last on the photo, `remembered`).
/// A saved face this photo's people don't have picks no chip (an index past them) and says so.
fn face_and_note(st: &PeopleState, now: Option<(Option<usize>, bool)>, remembered: Option<usize>) -> (Option<usize>, Option<String>) {
    let people = st.ready.as_ref().map(|p| p.parsing.people.len());
    let missing = people.is_some() && matches!(now, Some((None, false)));
    let note = match (people, &st.error) {
        _ if st.busy => Some("Finding people…".to_string()),
        (Some(0), _) => Some("No people found".into()),
        (Some(_), _) if missing => Some("Face not in this photo".into()),
        (None, Some(e)) => Some(e.clone()),
        (None, None) => Some("Finding people…".into()),
        _ => None,
    };
    let n = people.unwrap_or(0);
    let face = match now {
        _ if missing => Some(n),
        Some((person, _)) => person.filter(|i| *i < n),
        None => remembered.filter(|i| *i < n),
    };
    (face, note)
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

/// Draw the picker over `canvas` (the image view) for `photo`, and make or change masks from its clicks.
pub(crate) fn overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, photo: PhotoId) {
    let ctx = ui.ctx().clone();
    if app.ui.right != RightPanel::Masking {
        ctx.data_mut(|d| d.remove::<PhotoId>(asked_id()));
        return;
    }
    let st = app.session.people_of(photo);
    // a mask asked for before the people were found
    if let Some(Pending(params)) = ctx.data(|d| d.get_temp::<Pending>(pending_id(photo))) {
        if st.ready.is_some() {
            ctx.data_mut(|d| d.remove::<Pending>(pending_id(photo)));
            if let Err(e) = app.run("selectPeople.add", params) {
                app.toast_error(&ctx, e);
            }
        } else if let Some(e) = &st.error {
            ctx.data_mut(|d| d.remove::<Pending>(pending_id(photo)));
            app.toast_error(&ctx, format!("Select People: {e}"));
        }
    }
    let part = active_part(app, photo);
    if !is_open(app, &ctx, photo) && part.is_none() {
        return;
    }
    // (asked once per photo while the panel is open, not from every frame: a click on the People tile asks again)
    if ctx.data(|d| d.get_temp::<PhotoId>(asked_id())) != Some(photo) {
        ctx.data_mut(|d| d.insert_temp(asked_id(), photo));
        app.session.people_find(photo, false);
    }
    if st.busy || st.ready.is_none() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    if app.ui.fullscreen || app.ui.tool_overlay == ToolOverlay::Never {
        return;
    }
    let ready = st.ready.clone();
    let textures = ready.as_ref().map(|p| thumbs(&ctx, photo, p)).unwrap_or_default();
    let chips: Vec<FaceChip> = ready
        .as_ref()
        .map(|p| {
            p.parsing.people.iter().enumerate().map(|(i, q)| FaceChip { texture: textures.get(i).map(|t| t.id()), name: person_name(q, i) }).collect()
        })
        .unwrap_or_default();
    let now = part.as_ref().and_then(|(_, shape)| current(shape, ready.as_deref()));
    let selected: Vec<usize> = now.iter().flat_map(|(picks, ..)| picks).filter_map(|p| Pick::ALL.iter().position(|q| q == p)).collect();
    let remembered = ctx.data(|d| d.get_temp::<usize>(face_id(photo)));
    let (face, note) = face_and_note(&st, now.as_ref().map(|(_, person, everyone)| (*person, *everyone)), remembered);
    // a dot on each part that has a mask of its own for the face shown
    let develop = app.session.develop_of(photo);
    let has_mask = |p: &Pick| match (&ready, &develop) {
        (Some(parsed), Some(d)) => {
            let n = parsed.parsing.people.len();
            face.is_none_or(|f| f < n) && mask_of(d, parsed, &[*p], face, None).is_some()
        }
        _ => false,
    };
    let items: Vec<PartItem> = if ready.is_some() {
        Pick::ALL.iter().map(|p| PartItem { key: p.id().into(), label: p.label().into(), group: group(*p), marked: has_mask(p) }).collect()
    } else {
        Vec::new()
    };
    let pk = Picker {
        id: "selectPeople",
        faces: &chips,
        face,
        parts: &items,
        selected_parts: &selected,
        folded: app.ui.flyout_open(FOLDED),
        note: note.as_deref(),
    };
    let picked = people_picker::show(ui, canvas, &pk);
    if let Some(i) = picked.hovered_part
        && let Some(&part) = Pick::ALL.get(i)
    {
        app.ui.part_hover = Some(crate::state::PeoplePartPreview { photo, person: face.filter(|k| *k < chips.len()), part });
    }
    if picked.toggle_fold {
        app.ui.toggle_flyout(FOLDED);
    }
    let face_value = |f: Option<usize>| f.map_or(json!("all"), |i| json!(i));
    let ids_of = |sel: &[usize]| -> Vec<&'static str> { sel.iter().filter_map(|i| Pick::ALL.get(*i)).map(|p| p.id()).collect() };
    if let Some(choice) = picked.face {
        ctx.data_mut(|d| match choice {
            Some(i) => {
                d.insert_temp(face_id(photo), i);
            }
            None => {
                d.remove::<usize>(face_id(photo));
            }
        });
        // changes whose the selected mask is (or selects the mask of those parts of that face); one is made when none is selected
        let parts = if selected.is_empty() { vec!["entirePerson"] } else { ids_of(&selected) };
        let how = if part.is_some() { "face" } else { "part" };
        pick(app, &ctx, json!({"parts": parts, "face": face_value(choice), "how": how}));
    }
    if let Some(sel) = picked.parts.filter(|s| !s.is_empty()) {
        // a click: a mask of its own (the selected one is kept as it is); ⌘-click: the selected mask gains or loses the part
        // (a face this photo's people don't have, shown as no chip, is everyone's here: never an index past them)
        let shown = face.filter(|i| *i < chips.len());
        let (how, whose) = match (picked.parts_add, &part) {
            // the selected mask keeps its own face
            (true, Some(_)) => ("add", Value::Null),
            (true, None) => ("add", face_value(shown)),
            (false, _) => ("part", face_value(shown)),
        };
        pick(app, &ctx, json!({"parts": ids_of(&sel), "face": whose, "how": how}));
    }
}

/// One click of the picker, by `selectPeople.pick`.
fn pick(app: &mut LightcraftApp, ctx: &egui::Context, params: Value) {
    if let Err(e) = app.run("selectPeople.pick", params) {
        app.toast_error(ctx, e);
    }
}

#[cfg(test)]
#[path = "select_people/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "select_people/tests_per_part.rs"]
mod tests_per_part;
#[cfg(test)]
#[path = "select_people/tests_round.rs"]
mod tests_round;
