//! UI commands of the fork (`fork/merging.md`).

use super::super::{LightcraftApp, Value, json};

/// The `selectPeople.preview` UI command: show or clear a live overlay preview of a person part
/// from the photo's saved people parse without creating a mask, adding undo steps, or running a model.
pub(super) fn select_people_preview_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use lightcraft_engine::select_people::Pick;
    if p.get("clear").and_then(Value::as_bool) == Some(true) || p.get("part").is_none_or(Value::is_null) {
        app.ui.people_part_preview = None;
        return Ok(json!({"preview": Value::Null}));
    }
    let part_id = p.get("part").and_then(Value::as_str).ok_or("selectPeople.preview: `part` must be a part id string")?;
    let part = Pick::from_id(part_id).ok_or_else(|| {
        let ids: Vec<&str> = Pick::ALL.iter().map(|pk| pk.id()).collect();
        format!("selectPeople.preview: unknown part `{part_id}` ({})", ids.join("|"))
    })?;
    let person_val = p.get("person").or_else(|| p.get("face"));
    let person = match person_val {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "all" => None,
        Some(v) => {
            let k = v.as_u64().and_then(|k| usize::try_from(k).ok()).ok_or("selectPeople.preview: `person` must be an index or \"all\"")?;
            Some(k)
        }
    };
    let photo = app.session.active().ok_or("selectPeople.preview: no active photo")?;
    // Read-only lookup of the saved parse: never start a model run per hover/preview.
    let ready = app.session.people_of(photo).ready.is_some();
    app.ui.people_part_preview = Some(crate::state::PeoplePartPreview { photo, person, part });
    Ok(json!({
        "preview": {
            "photo": photo.0,
            "person": person.map_or(json!("all"), |k| json!(k)),
            "part": part.id(),
        },
        "ready": ready,
    }))
}

/// The UI commands the fork's own modules answer; `None` means "not one of theirs".
pub(super) fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(r) = crate::panels::match_look::command(app, id, p) {
        return Some(r);
    }
    if id == "dialog.learnEdits" || id.starts_with("learnEdits.") {
        return Some(crate::learn_edits::command(app, id, p));
    }
    if id.starts_with("photoMenu.") {
        return Some(crate::panels::photo_menu::command(app, id, p));
    }
    if id.starts_with("view.editSection")
        && let Some(r) = crate::panels::edit_sections::command(app, id, p)
    {
        return Some(r);
    }
    if id.starts_with("favorites.")
        && let Some(r) = crate::favorites::command(app, id, p)
    {
        return Some(r);
    }
    if id.starts_with("view.toolStrip")
        && let Some(r) = crate::panels::tool_strip_order::command(app, id, p)
    {
        return Some(r);
    }
    // (`portrait.copy` and `portrait.paste` are engine commands)
    if id.starts_with("portrait.") && !matches!(id, "portrait.copy" | "portrait.paste") {
        return Some(crate::panels::portrait::command(app, id, p));
    }
    if id == "masks.detach" {
        return Some(crate::panels::mask_float::command(app, p));
    }
    if id.starts_with("topBar.") {
        return Some(crate::panels::topbar_items::command(app, id, p));
    }
    None
}
