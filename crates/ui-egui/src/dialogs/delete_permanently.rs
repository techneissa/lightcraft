//! Delete Permanently and Empty Recently Deleted: what happens to the photos' files.
//!
//! The setting (Settings ▸ General ▸ Culling ▸ Delete Permanently, [`DeleteFiles`]) picks it once;
//! on Ask Each Time this dialog asks: Move to Trash, Keep Files, or Cancel. Local photos (browsed
//! from a folder, never in the library) have nothing to be removed from: their files always go to
//! the Trash, so a set of only Local photos gets a plain Cancel / Move to Trash question. The engine
//! commands take `files: "keep" | "trash"` (`crates/engine/src/file_trash.rs`). [`run_item`] is
//! where menus, context menus and keys arrive; a command run by id (the control channel, MCP)
//! never asks and keeps the files unless it says `trash`. Empty Recently Deleted also offers the paths of the files no
//! other photo of the library uses (Copy File Paths, official #5525), for whoever keeps the files and clears them later.

use serde_json::{Value, json};

use lightcraft_engine::catalog::PhotoId;

use crate::LightcraftApp;
use crate::state::Dialog;
use crate::theme::Tokens;

const DELETE: &str = "photo.deletePermanently";
const EMPTY: &str = "library.emptyRecentlyDeleted";

/// A command that `run_item` sends through the setting.
pub(crate) fn handles(id: &str) -> bool {
    id == DELETE || id == EMPTY
}

/// The photos the command would remove.
fn targets(app: &LightcraftApp, id: &str, params: &Value) -> Vec<PhotoId> {
    if id == EMPTY {
        return app.session.catalog.photos().filter(|p| p.in_recently_deleted()).map(|p| p.id).collect();
    }
    match params.get("ids").and_then(Value::as_array) {
        Some(ids) => ids.iter().filter_map(Value::as_u64).map(PhotoId).collect(),
        None => app.session.selected(),
    }
}

/// What an open question is about. Anything else there by the time it is answered, and nothing is removed.
#[derive(Clone, Debug)]
pub struct Asked {
    /// `Session::library_generation`.
    library: u64,
    /// What the command was run with.
    params: Value,
    /// The photos counted, sorted.
    ids: Vec<PhotoId>,
    /// Empty Recently Deleted: the source paths the library stops using, sorted (else empty).
    paths: std::sync::Arc<[String]>,
    /// The browser's pending answer to Copy File Paths.
    copy_result: Option<std::sync::Arc<std::sync::OnceLock<bool>>>,
}

/// The source paths the library stops using when Recently Deleted is emptied; none for the other command.
fn unused_paths(app: &LightcraftApp, id: &str) -> Vec<String> {
    if id == EMPTY { lightcraft_engine::cmd::library::recently_deleted_files(&app.session.catalog).1 } else { Vec::new() }
}

/// The question waits for the browser's answer to Copy File Paths: it can't be answered or closed until then.
pub(crate) fn waits_for_path_copy(app: &LightcraftApp, dlg: &Dialog) -> bool {
    matches!(dlg, Dialog::DeletePermanently { .. }) && app.ui.delete_asked.as_ref().is_some_and(|a| a.copy_result.is_some())
}

/// The photos the command would remove, in the order [`Asked`] keeps them.
fn asked_about(app: &LightcraftApp, id: &str, params: &Value) -> Vec<PhotoId> {
    let mut ids = targets(app, id, params);
    ids.sort_unstable_by_key(|id| id.0);
    ids
}

/// A menu, context-menu or key run of Delete Permanently / Empty Recently Deleted: with Ask Each
/// Time it opens the dialog (nothing runs yet), else it runs with the setting's choice and says
/// what happened. `None`: not one of these commands, or `files` was given: run as usual.
pub(crate) fn run_item(app: &mut LightcraftApp, id: &str, params: &mut Value) -> Option<Result<Value, String>> {
    if !handles(id) || params.get("files").is_some() {
        return None;
    }
    let ids = targets(app, id, params);
    let n = ids.len();
    if n == 0 {
        return None;
    }
    // the menus offer this as soon as one selected photo is in Recently Deleted: the others never go with it (#551)
    let deleted = ids.iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| p.deleted)).count();
    if deleted > 0 && deleted < n {
        let why = crate::i18n::tr("Some selected photos are not in Recently Deleted: nothing was removed. Select only deleted photos.");
        say(app, why);
        return Some(Err(why.to_string()));
    }
    let local = ids.iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| p.local)).count();
    let Some(files) = app.ui.settings.delete_files.param() else {
        let ids = asked_about(app, id, params);
        let paths = unused_paths(app, id).into();
        app.ui.delete_asked = Some(Asked { library: app.session.library_generation(), params: params.clone(), ids, paths, copy_result: None });
        app.ui.dialog = Some(Dialog::DeletePermanently { count: n, local, empty: id == EMPTY, files: "trash".into() });
        return Some(Ok(Value::Null));
    };
    Some(run(app, id, params.clone(), files))
}

/// Run the command with `files`, then say how it went.
fn run(app: &mut LightcraftApp, id: &str, mut params: Value, files: &str) -> Result<Value, String> {
    params["files"] = json!(files);
    let r = app.run(id, params);
    match &r {
        Ok(r) => say(app, &outcome(r)),
        Err(e) => say(app, e),
    }
    r
}

fn say(app: &mut LightcraftApp, text: &str) {
    if text.is_empty() {
        return;
    }
    let until = app.tick_now() + 6.0;
    app.ui.toast = Some((text.to_string(), until, None));
}

/// The toast for a result: nothing when no file was asked for.
fn outcome(r: &Value) -> String {
    let trashed = r["trashed"].as_array().map_or(0, Vec::len);
    let failed = r["failed"].as_array().map_or(0, Vec::len);
    let kept = if failed == 0 {
        String::new()
    } else {
        let why = r["failed"][0][1].as_str().unwrap_or_default();
        crate::i18n::tr_format!(
            "Could not move {failed} file{} to the Trash, so the photos stayed in the library: {why}",
            if failed == 1 { "" } else { "s" },
            failed = failed,
            why = why
        )
    };
    let moved = match trashed {
        0 => String::new(),
        1 => crate::i18n::tr("Moved 1 file to the Trash. Undo brings back the photo, not the file: get the file back from the Trash.").to_string(),
        n => crate::i18n::tr_format!(
            "Moved {n} files to the Trash. Undo brings back the photos, not the files: get the files back from the Trash.",
            n = n
        ),
    };
    [moved, kept].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The dialog's title: "Delete 3 Photos Permanently?", or "Move 3 Photos to the Trash?" for Local photos.
pub(crate) fn title(dlg: &Dialog) -> String {
    let Dialog::DeletePermanently { count, local, .. } = dlg else { return String::new() };
    match (*local == *count, *count) {
        (true, 1) => crate::i18n::tr("Move 1 Photo to the Trash?").to_string(),
        (true, n) => crate::i18n::tr_format!("Move {n} Photos to the Trash?", n = n),
        (false, 1) => crate::i18n::tr("Delete 1 Photo Permanently?").to_string(),
        (false, n) => crate::i18n::tr_format!("Delete {n} Photos Permanently?", n = n),
    }
}

/// The text of the dialog: what each choice does.
pub(crate) fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, dlg: &Dialog) {
    let Dialog::DeletePermanently { count, local, empty, .. } = dlg else { return };
    if local == count {
        let what = match (*empty, *count) {
            (true, 1) => crate::i18n::tr("The photo in Recently Deleted leaves LightCraft, and its file goes to the Trash.").to_string(),
            (true, n) => crate::i18n::tr_format!("All {n} photos in Recently Deleted leave LightCraft, and their files go to the Trash.", n = n),
            (false, 1) => crate::i18n::tr("This photo leaves LightCraft, and its file goes to the Trash.").to_string(),
            (false, n) => crate::i18n::tr_format!("These {n} photos leave LightCraft, and their files go to the Trash.", n = n),
        };
        ui.label(what);
        ui.label(
            egui::RichText::new(crate::i18n::tr(
                "The files and their XMP sidecars go to the Trash, and you can get them back from there. Undo brings back the photos, not the files.",
            ))
            .color(t.text_dim),
        );
        return;
    }
    let what = match (*empty, *count) {
        (true, 1) => crate::i18n::tr("The photo in Recently Deleted will be removed from your library.").to_string(),
        (true, n) => crate::i18n::tr_format!("All {n} photos in Recently Deleted will be removed from your library.", n = n),
        (false, 1) => crate::i18n::tr("This photo will be removed from your library.").to_string(),
        (false, n) => crate::i18n::tr_format!("These {n} photos will be removed from your library.", n = n),
    };
    ui.label(what);
    ui.add_space(4.0);
    ui.label(egui::RichText::new(crate::i18n::tr("Move to Trash")).strong());
    ui.label(
        egui::RichText::new(crate::i18n::tr(
            "Their files and XMP sidecars go to the Trash, and you can get them back from there. Undo brings back the photos, not the files.",
        ))
        .color(t.text_dim),
    );
    ui.add_space(4.0);
    ui.label(egui::RichText::new(crate::i18n::tr("Keep Files")).strong());
    ui.label(
        egui::RichText::new(crate::i18n::tr(
            "LightCraft forgets the photos. Their files stay in their folders, and a folder you open again can show them as new photos.",
        ))
        .color(t.text_dim),
    );
    if *local > 0 {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!(
                "{n} of them are Local photos (browsed, not in your library): their files go to the Trash either way.",
                n = local
            ))
            .color(t.text_dim),
        );
    }
    // (taken out meanwhile: the buttons need the app)
    if let Some(mut asked) = app.ui.delete_asked.take() {
        if !asked.paths.is_empty() {
            let paths = asked.paths.clone();
            super::super::kept_path_buttons(app, ui, &paths, &mut asked.copy_result);
        }
        app.ui.delete_asked = Some(asked);
    }
}

/// The second button of a set with library photos in it, which have files to keep: Keep Files, between Cancel and the
/// confirm.
pub(in crate::dialogs) fn extra_button(dlg: &Dialog) -> Option<super::super::FooterSpec> {
    matches!(dlg, Dialog::DeletePermanently { count, local, .. } if local < count).then(|| super::super::FooterSpec {
        label: crate::i18n::tr("Keep Files").to_string(),
        name: "button:dialogKeepFiles".into(),
        enabled: true,
        primary: false,
    })
}

/// Keep Files was chosen: the confirm leaves the files on disk.
pub(in crate::dialogs) fn keep_files(dlg: &mut Dialog) {
    if let Dialog::DeletePermanently { files, .. } = dlg {
        *files = "keep".into();
    }
}

/// The dialog's confirm (Move to Trash, or Keep Files with `files` set to keep).
pub(crate) fn confirm(app: &mut LightcraftApp, dlg: &Dialog) -> Result<Value, String> {
    let Dialog::DeletePermanently { empty, files, .. } = dlg else { return Ok(Value::Null) };
    let id = if *empty { EMPTY } else { DELETE };
    let mut params = json!({});
    if waits_for_path_copy(app, dlg) {
        return Err(crate::i18n::tr("Waiting for clipboard access…").to_owned());
    }
    if let Some(asked) = app.ui.delete_asked.take() {
        // another library opened, or photos trashed, restored or selected meanwhile (an agent, a command):
        // the question no longer says what would be removed (#4894, fork issue #551)
        if asked.library != app.session.library_generation() {
            return Err(crate::i18n::tr("Another library was opened since you were asked: nothing was removed").to_string());
        }
        // (another photo can start or stop using a file while the ids stay the same: the paths are compared too)
        if asked_about(app, id, &asked.params) != asked.ids || unused_paths(app, id).as_slice() != &asked.paths[..] {
            let why = if *empty {
                crate::i18n::tr(
                    "Recently Deleted changed since you were asked: nothing was removed. Choose Empty Recently Deleted again to see what it holds now.",
                )
            } else {
                crate::i18n::tr("The selected photos changed since you were asked: nothing was removed. Choose Delete Permanently again.")
            };
            return Err(why.to_string());
        }
        params = asked.params;
    }
    // (the error is told in the toast: the dialog closes either way)
    let _ = run(app, id, params, files);
    Ok(Value::Null)
}
