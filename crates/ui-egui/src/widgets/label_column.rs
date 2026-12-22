//! A fixed slider label column (issues #21, #29). The Edit and Masking panels fix one width for the labels of all
//! their sliders, from the common labels of the panel (the widest of Light, Color and Effects in Edit), so opening or
//! closing a section never moves a label or a track and short labels leave no wide gap. A label wider than the column
//! shrinks a little, then wraps onto two lines at that smaller size ([`fit`]); its row grows to hold them. A label that
//! still does not fit (one long word, issue #403) is never cut: it takes a line of its own above the track.
//! Outside those panels the column still follows the widest label drawn (`shared_column_width`).

use std::sync::Arc;

use egui::{Color32, FontId, Id, Rect, Sense, Ui, epaint::text::LayoutJob, pos2, vec2};

/// The width in force this pass: (pass number, width).
fn active_key() -> Id {
    Id::unique("slider-fixed-label-column")
}

/// Fix the label column of the sliders drawn until [`release`] to the widest of `labels()` (the common labels,
/// translated, at the normal slider label font). `kind` names the panel; the width is kept per panel, font size and language, so `labels` runs once.
pub(crate) fn fix(ui: &Ui, kind: &'static str, labels: impl FnOnce() -> Vec<&'static str>) {
    let ctx = ui.ctx();
    let font = crate::theme::Tokens::get(ctx).font(super::super::LABEL_FONT);
    let cache = Id::unique(("slider-label-column", kind, font.size.to_bits(), crate::i18n::language().code()));
    let width = match ctx.data(|d| d.get_temp::<f32>(cache)) {
        Some(w) => w,
        None => {
            let w = labels()
                .into_iter()
                .map(|l| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), egui::Color32::WHITE).size().x)
                .fold(0.0_f32, f32::max);
            ctx.data_mut(|d| d.insert_temp(cache, w));
            w
        }
    };
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(active_key(), (pass, width)));
}

/// Go back to the labels sizing the column themselves.
pub(crate) fn release(ui: &Ui) {
    ui.ctx().data_mut(|d| d.remove::<(u64, f32)>(active_key()));
}

/// The fixed label width of this pass, if a panel fixed one.
pub(in crate::widgets) fn fixed(ui: &Ui) -> Option<f32> {
    let (pass, width) = ui.ctx().data(|d| d.get_temp::<(u64, f32)>(active_key()))?;
    (pass == ui.ctx().cumulative_pass_nr()).then_some(width)
}

/// The smallest a label shrinks to before it wraps onto two lines ("slightly smaller" than the normal size).
const SMALL_FONT: f32 = 11.0;

/// The smallest a wrapped label's font gets when two lines at [`SMALL_FONT`] still do not fit.
const SMALLEST_FONT: f32 = 9.5;

/// The padding above and below a label's lines in a row that grew for them.
const ROW_PAD: f32 = 8.0;

/// `text` laid out to fit `width` (left-aligned): the normal font if it fits, else a slightly smaller one (down to
/// [`SMALL_FONT`]), else two lines at that size (smaller still if a word needs it). `None`: it does not fit.
fn fit(ui: &Ui, text: &str, normal: &FontId, width: f32, color: Color32) -> Option<Arc<egui::Galley>> {
    let floor = SMALL_FONT.min(normal.size);
    let mut size = normal.size;
    loop {
        let galley = ui.painter().layout_no_wrap(text.to_string(), FontId { size, ..normal.clone() }, color);
        if galley.size().x <= width {
            return Some(galley);
        }
        if size <= floor {
            break;
        }
        size = (size - 0.5).max(floor);
    }
    let mut size = floor;
    loop {
        let mut job = LayoutJob::simple(text.to_string(), FontId { size, ..normal.clone() }, color, width);
        job.wrap.max_rows = 2;
        let galley = ui.painter().layout_job(job);
        // (a word wider than the column would be broken in the middle; shrink further instead)
        let words_fit = text.split_whitespace().all(|w| ui.painter().layout_no_wrap(w.to_string(), galley_font(&galley), color).size().x <= width);
        if !galley.elided && galley.size().x <= width && galley.rows.len() <= 2 && words_fit {
            return Some(galley);
        }
        if size <= SMALLEST_FONT {
            break;
        }
        size = (size - 0.5).max(SMALLEST_FONT);
    }
    None
}

/// A fixed column's label, laid out.
pub(in crate::widgets) struct Placed {
    pub(in crate::widgets) galley: Arc<egui::Galley>,
    /// It does not fit the column: it takes a line of its own above the track and value.
    own_line: bool,
}

/// `text` for a column `column` wide ([`fit`]), else on its own line `line` wide: whole, wrapped if even that is too
/// narrow.
pub(in crate::widgets) fn place(ui: &Ui, text: &str, normal: &FontId, column: f32, line: f32, color: Color32) -> Placed {
    match fit(ui, text, normal, column, color) {
        Some(galley) => Placed { galley, own_line: false },
        None => {
            let job = LayoutJob::simple(text.to_string(), normal.clone(), color, line.max(1.0));
            Placed { galley: ui.painter().layout_job(job), own_line: true }
        }
    }
}

/// Allocate a slider row for `label` (`None` outside a fixed column) and give its rects: row, label, track, value. A
/// normal row is `base_h` high; one grows for a label on two lines, or for a label on a line of its own.
pub(in crate::widgets) fn row(ui: &mut Ui, label: Option<&Placed>, base_h: f32, label_w: f32, value_w: f32) -> (Rect, Rect, Rect, Rect) {
    let line = label.filter(|l| l.own_line).map_or(0.0, |l| l.galley.size().y);
    let height = match label {
        Some(l) if l.own_line => line + base_h,
        Some(l) => base_h.max(l.galley.size().y + ROW_PAD),
        None => base_h,
    };
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let (mut name, track, value) = super::super::slider::slider_columns(row.with_min_y(row.top() + line), base_h, label_w, value_w);
    if line > 0.0 {
        let pad = super::super::slider::SLIDER_PAD;
        name = Rect::from_min_max(pos2(row.left() + pad, row.top()), pos2(row.right() - pad, row.top() + line));
    }
    (row, name, track, value)
}

/// The font `galley` was laid out in.
fn galley_font(galley: &egui::Galley) -> FontId {
    galley.job.sections.first().map_or_else(FontId::default, |s| s.format.font_id.clone())
}
