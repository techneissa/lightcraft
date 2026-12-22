//! The fork's modules of `dialogs` (`fork/merging.md`).

use super::{FooterSpec, footer_buttons, host_ui};

#[path = "animated_gif.rs"]
pub mod animated_gif;
#[path = "delete_permanently.rs"]
pub(crate) mod delete_permanently;
#[path = "delete_rejected.rs"]
pub(crate) mod delete_rejected;
#[path = "hair_edges.rs"]
pub mod hair_edges;
#[path = "people_parts.rs"]
pub mod people_parts;
#[path = "quick_delete.rs"]
pub(crate) mod quick_delete;

/// What [`question`] was answered with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    /// The button at this index.
    Button(usize),
    /// Closed without one (Escape, a click outside).
    Closed,
}

/// A small framework dialog the app opens by itself, over Settings too: `body` and one row of `buttons`. (An egui
/// window would lie behind the framework's dialogs, which hold the modal layer.) `None` while it stays open.
pub(crate) fn question(
    ctx: &egui::Context,
    id: &'static str,
    title: String,
    width: f32,
    buttons: &[FooterSpec],
    mut body: impl FnMut(&mut egui::Ui),
) -> Option<Answer> {
    use craft::ui::contract::{Bind, Props as _, ShowContainer as _};
    if craft::ui::runtime::measure::active(ctx) {
        return None;
    }
    let picked = std::cell::Cell::new(None);
    let mut closed = false;
    host_ui(ctx, egui::Id::unique(id).with("host"), |ui| {
        let output = craft::ui::dialog::Dialog::new(title)
            .id_salt(id)
            .opened(Bind::given(true))
            .footer(|ui, _| {
                if let Some(at) = footer_buttons(ui, id, buttons) {
                    picked.set(Some(at));
                }
            })
            .show(ui, |ui, _| {
                ui.set_width(width);
                body(ui);
            })
            .output;
        closed = output.closed.is_some();
    });
    picked.get().map(Answer::Button).or(closed.then_some(Answer::Closed))
}
