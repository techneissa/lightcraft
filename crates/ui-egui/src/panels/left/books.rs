//! The Books section of the side bar: one row per book, like albums. Click a row to open the book in
//! the Book view; double-click, or Rename… in its menu, to rename it in the row (Return or a click
//! away saves, Esc cancels, an empty or taken name is refused); Duplicate and Delete… (which asks)
//! are in the menu too. Photos dragged from the grid onto a row are added to the book.
use super::albums::pointer_over_row;
use super::rows::{MenuAt, ROW_HEIGHT, SideEvent, SideRow, SideSpec, entry, host_menu, mark_renaming, rename_field, side_list};
use super::{Icon, LightcraftApp, Tokens, json, pos2, register, vec2};
use crate::panels::book::Prompt;

/// The Books block below the sections: a header with a + that makes an empty book, then a row per book.
pub(super) fn books_block(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.add_space(14.0);
    let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), egui::Sense::hover());
    register(ui, "bookHeader", header);
    ui.painter().text(
        pos2(header.left() + 18.0, header.center().y),
        egui::Align2::LEFT_CENTER,
        crate::i18n::tr("Books"),
        t.semibold(12.5),
        t.text_dim,
    );
    let edge = super::sections::visible_right(ui).min(header.right());
    let mut hdr = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(pos2(edge - 50.0, header.top()), pos2(edge, header.bottom())))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    if crate::widgets::icon_button(&mut hdr, "bookNew", Icon::Plus, vec2(26.0, 26.0), false, true, "Create Book").clicked() {
        let ctx = ui.ctx().clone();
        new_book(app, &ctx);
    }
    if app.session.books.books.is_empty() {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), egui::Sense::hover());
        register(ui, "bookEmpty", r);
        ui.painter().text(pos2(r.left() + 18.0, r.center().y), egui::Align2::LEFT_CENTER, crate::i18n::tr("No books yet"), t.font(13.0), t.text_dim);
    }
    books_rows(app, ui);
}

/// The rows of the books.
fn books_rows(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let books: Vec<(u32, String, usize)> = app.session.books.books.iter().map(|b| (b.id, b.name.clone(), b.photos().len())).collect();
    let key_of = |id: u32| format!("book:{id}");
    let mut rows: Vec<SideRow> = books.iter().map(|(id, name, n)| SideRow::new(key_of(*id), "bookmark", name.clone()).count(Some(*n))).collect();
    let selected = app.session.books.current.filter(|_| app.ui.view == crate::state::ViewMode::Book).map(key_of);
    let book_of = |key: &str| books.iter().map(|(id, ..)| *id).find(|id| key_of(*id) == key);
    mark_renaming(app, &mut rows);
    let spec = SideSpec::new("books", crate::i18n::tr("Books"), app.ui.show_counts).selected(selected.as_deref()).flat();
    let out = side_list(ui, spec, rows);
    rename_field(app, ui, &out);
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Activate(key) => {
                if let Some(id) = book_of(key) {
                    let _ = app.run("view.book", json!({"book": id}));
                }
            }
            SideEvent::DoubleClick(key) => {
                if let Some(id) = book_of(key) {
                    crate::inline_rename::begin(app, crate::inline_rename::Kind::Book(id));
                }
            }
            SideEvent::Open { .. } => {}
            SideEvent::Menu { key, at } => request = Some((key.clone(), MenuAt::Point(*at))),
        }
    }
    for row in &out.shown {
        if let Some(id) = book_of(&row.key) {
            drop_target(app, ui, row.rect, id);
        }
    }
    host_menu(ui, "books", crate::i18n::tr("Books"), out.response.as_ref(), request, |ui, key| {
        let Some(id) = book_of(key) else { return };
        if entry("book", crate::i18n::tr("Open Book")).show(ui) {
            let _ = app.run("view.book", json!({"book": id}));
        }
        if entry("book", crate::i18n::tr("Rename…")).show(ui) {
            crate::inline_rename::begin(app, crate::inline_rename::Kind::Book(id));
        }
        if entry("book", crate::i18n::tr("Duplicate")).show(ui)
            && let Err(e) = app.run("book.duplicate", json!({"book": id}))
        {
            app.toast(&ctx, e);
        }
        if entry("book", crate::i18n::tr("Delete…")).show(ui) {
            app.ui.book.prompt = Some(Prompt::DeleteBook { book: id });
        }
    });
}

/// Photos dragged over a book's row: outlined, and added when released.
fn drop_target(app: &mut LightcraftApp, ui: &mut egui::Ui, row: egui::Rect, book: u32) {
    let Some(ids) = app.ui.dragging_photos.clone() else { return };
    if !pointer_over_row(ui, row) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(row.shrink2(vec2(8.0, 1.0)), 4.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    if ui.input(|i| i.pointer.primary_released()) {
        app.ui.dragging_photos = None;
        crate::panels::book::add_photos_to_book(app, ui.ctx(), book, ids);
    }
}

/// The header's +: an empty book, named in its row.
fn new_book(app: &mut LightcraftApp, ctx: &egui::Context) {
    match app.run("book.create", json!({"empty": true})) {
        Ok(b) => {
            if let Some(id) = b["id"].as_u64().and_then(|i| u32::try_from(i).ok()) {
                crate::inline_rename::begin(app, crate::inline_rename::Kind::Book(id));
            }
            let _ = app.run("view.book", json!({}));
        }
        Err(e) => app.toast(ctx, e),
    }
}
