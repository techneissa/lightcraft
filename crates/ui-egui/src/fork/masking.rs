//! The Masking panel: create masks, edit components and local adjustments. The mask list above it is `mask_list`.

use craft::theme::TypeRole;
use egui::{Color32, CornerRadius, Rect, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, LocalAdjustments, MaskShape, Section, Track};
use serde_json::json;

use super::edit::apply_slider_out;
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::button::Button;
use crate::widgets::{divider, icon_button, register, slider, slider_salted, text_button};

#[path = "../panels/mask_controls.rs"]
pub(in crate::panels) mod controls;
use controls::{Hit, measuring};
use craft::ui::contract::{Bind, Props as _, Show as _};

/// A checkbox of this panel, published as `widget`; `hint` on hover. Whether it was switched.
fn check(ui: &mut egui::Ui, widget: &str, label: &str, hint: &str, value: &mut bool) -> bool {
    let real = !measuring(ui);
    let out = craft::ui::choice::Checkbox::new(Bind::given(*value))
        .id_salt(("mask-check", widget))
        .label(crate::i18n::tr(label).to_owned())
        .enabled(real && ui.is_enabled())
        .show(ui);
    if !real {
        return false;
    }
    crate::widgets::register_response(widget, out.response.rect, &out.response);
    if !hint.is_empty() {
        let _ = out.response.clone().on_hover_text(crate::i18n::tr(hint));
    }
    match out.events.committed().copied().filter(|_| ui.is_enabled()) {
        Some(next) if next != *value => {
            *value = next;
            true
        }
        _ => false,
    }
}

impl LightcraftApp {
    pub(crate) fn mask_preview_photo(&self) -> Option<&lightcraft_catalog::Photo> {
        if self.ui.view != crate::state::ViewMode::Detail || self.ui.right != crate::state::RightPanel::Masking || self.ui.fullscreen {
            return None;
        }
        self.session.catalog.photo(self.session.active()?).filter(|photo| !photo.develop.masks.is_empty()).map(AsRef::as_ref)
    }

    /// A new edit replaces the settings Arc. Stop previewing at once so the user sees the edit,
    /// even if the mask list and the photo id stayed the same.
    pub(crate) fn mask_effects_hidden(&self) -> bool {
        self.ui
            .masks_hidden
            .as_ref()
            .is_some_and(|(id, settings)| self.mask_preview_photo().is_some_and(|p| p.id == *id && std::sync::Arc::ptr_eq(&p.develop, settings)))
    }

    /// Two commands can leave the panel or photo and come back before the next frame.
    pub(crate) fn end_stale_mask_preview(&mut self) {
        if self.ui.masks_hidden.is_some() && !self.mask_effects_hidden() {
            self.ui.masks_hidden = None;
        }
    }
}

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, step: f64, decimals: u8, track: Track) -> ControlSpec {
    ControlSpec { id, label, section: Section::Light, min, max, default: 0.0, step, decimals, track }
}

/// Local adjustment sliders (key = `LocalAdjustments` field name).
pub const LOCAL: &[ControlSpec] = &[
    spec("temp", "Temp", -100.0, 100.0, 1.0, 0, Track::Temp),
    spec("tint", "Tint", -100.0, 100.0, 1.0, 0, Track::Tint),
    spec("exposure", "Exposure", -4.0, 4.0, 0.01, 2, Track::Centered),
    spec("contrast", "Contrast", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("highlights", "Highlights", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("shadows", "Shadows", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("whites", "Whites", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("blacks", "Blacks", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("texture", "Texture", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("clarity", "Clarity", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("dehaze", "Dehaze", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("hue", "Hue", -100.0, 100.0, 1.0, 0, Track::Rainbow),
    spec("saturation", "Saturation", -100.0, 100.0, 1.0, 0, Track::Gradient { from: "#7a7a7a", to: "#e04a3a" }),
    spec("sharpness", "Sharpness", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("noise", "Noise", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("moire", "Moiré", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("defringe", "Defringe", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("lens_blur", "Lens Blur", 0.0, 100.0, 1.0, 0, Track::Plain),
];

/// How strongly the whole mask's adjustments apply.
pub(super) const AMOUNT: ControlSpec = ControlSpec {
    id: "amount",
    label: "Amount",
    section: Section::Light,
    min: 0.0,
    max: 200.0,
    default: 100.0,
    step: 1.0,
    decimals: 0,
    track: Track::Plain,
};

/// How far the mask's edge is refined (`mask.refine`).
pub(super) const REFINE: ControlSpec = ControlSpec {
    id: "refine",
    label: "Refine Edges",
    section: Section::Light,
    min: 0.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: Track::Plain,
};

/// The key a slider is kept under in the Masks tab's favourites, when it is one of the whole mask's adjustment
/// sliders (Adjust the Whole Mask, and the Lens Blur block): a local adjustment's key, `amount`, `refine` or
/// `decontaminate`. The panel opens the favourites scope around just those, because the sliders of a mask's parts
/// have ids of their own that are not these (a Color Range's `refine`).
pub(crate) fn favorite_key(spec_id: &str) -> Option<&'static str> {
    LOCAL
        .iter()
        .chain(LENS_BLUR)
        .map(|s| s.id)
        .chain([AMOUNT.id, REFINE.id, super::decontaminate::ID])
        .chain(super::mask_grading::SLIDERS.iter().map(|s| s.id))
        .find(|id| *id == spec_id)
}

pub fn local_get(a: &LocalAdjustments, key: &str) -> f64 {
    serde_json::to_value(a).ok().and_then(|v| v.get(key).and_then(|x| x.as_f64())).unwrap_or(0.0)
}

pub(crate) fn kind_label(s: &MaskShape) -> (&'static str, Icon) {
    match s {
        MaskShape::Brush { .. } => ("Brush", Icon::Brush),
        MaskShape::Linear { .. } => ("Linear Gradient", Icon::Linear),
        MaskShape::Radial { .. } => ("Radial Gradient", Icon::Radial),
        MaskShape::ColorRange { .. } => ("Color Range", Icon::Picker),
        MaskShape::LuminanceRange { .. } => ("Luminance Range", Icon::Sliders),
        MaskShape::DepthRange { .. } => ("Depth Range", Icon::Stack),
        MaskShape::Subject { .. } => ("Subject", Icon::Subject),
        MaskShape::Sky { .. } => ("Sky", Icon::Sky),
        MaskShape::Background { .. } => ("Background", Icon::Background),
        MaskShape::Object { .. } => ("Object", Icon::ObjectSelect),
        // (what SAM 3 selects for the Sky and Subject tools reads as those, not as a description)
        MaskShape::Prompt { text, .. } if text == "sky" => ("Sky", Icon::Sky),
        MaskShape::Prompt { text, .. } if text == lightcraft_engine::segment::SUBJECT_PROMPT => ("Subject", Icon::Subject),
        MaskShape::Prompt { .. } => ("Describe", Icon::Describe),
        MaskShape::People { .. } => ("People", Icon::PeopleParts),
        MaskShape::Landscape { .. } => ("Landscape", Icon::Sky),
    }
}

const TILE: f32 = 52.0;
const TILE_GAP: f32 = 6.0;
/// Room left and right of a tile's label.
const TILE_PAD: f32 = 3.0;

/// Columns, tile width and label size of the Create New Mask grid in `width`, `label(size)` being
/// the widest label at a font size: four tiles of up to 52 pt (at least 48), else three, else two —
/// the first that fits the labels at 10.5 pt, or at 9.5 pt before a column is dropped. A tile grows
/// past 52 pt for a long (translated) label. In a panel too narrow even for that, two tiles whose
/// labels are cut short.
#[allow(dead_code)] // the fork lays the tiles out with `mask_tiles::layout`
fn tile_layout(width: f32, label: impl Fn(f32) -> f32) -> (usize, f32, f32) {
    let room = |n: usize| ((width - (n as f32 - 1.0) * TILE_GAP) / n as f32).floor();
    for n in [4, 3, 2] {
        let w = room(n);
        if n == 4 && w < 48.0 {
            continue;
        }
        for size in [10.5, 9.5] {
            let need = (label(size) + 2.0 * TILE_PAD).ceil();
            if need <= w {
                return (n, w.min(TILE.max(need)), size);
            }
        }
    }
    (2, room(2).max(24.0), 9.5)
}

/// "Create New Mask" and, at its right, the switch between tiles with labels and icons only.
fn heading(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (icon, name) = if app.ui.mask_tiles_compact { (Icon::GridPhoto, "Show Labels") } else { (Icon::GridSquare, "Show Icons Only") };
            if Button::icon_only(icon, name).ghost().small().widget("button:maskTilesView").show(ui).clicked() {
                app.ui.mask_tiles_compact = !app.ui.mask_tiles_compact;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Create New Mask")).color(t.text_dim)).wrap());
            });
        });
    });
}

/// The tile's parts, top to bottom, in the view with labels.
const TILE_TOP: f32 = 5.0;
const TILE_ICON: f32 = 18.0;
const TILE_ICON_GAP: f32 = 2.0;
const TILE_BOTTOM: f32 = 4.0;

/// The Create New Mask buttons (`maskNew:{kind}` in both views): icon above label, or icons only with the name on
/// hover (issue #495). Every tile is a filled rounded rect spanning the panel's content width; hover and press
/// brighten the fill and add a border stroke so state does not rely on colour alone, and keyboard focus draws the
/// focus ring.
fn new_mask_tiles(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, tiles: &[(&str, &str, Icon)]) {
    let t = Tokens::get(ui.ctx());
    let compact = app.ui.mask_tiles_compact;
    let avail = ui.available_width();
    let (cols, size, gap, labels) = if compact {
        let (cols, w, gap) = super::mask_tiles::icons(avail, tiles.len());
        (cols, vec2(w, w), gap, Vec::new())
    } else {
        let widest = |size: f32| {
            let font = t.font(size);
            tiles
                .iter()
                .flat_map(|(_, l, _)| crate::i18n::tr(l).split_whitespace())
                .map(|word| {
                    let g = ui.painter().layout_no_wrap(word.to_string(), font.clone(), t.text_label);
                    // (+1 pt for 1x glyph pixel-snapping overhang inside the padded tile)
                    g.size().x.max(g.rect.width()) + 1.0
                })
                .fold(0.0, f32::max)
        };
        let (cols, w, font_size) = super::mask_tiles::layout(avail, tiles.len(), widest);
        let labels: Vec<_> = tiles
            .iter()
            .map(|(_, l, _)| {
                let wrap = w - 2.0 * super::mask_tiles::PAD;
                let mut job = egui::text::LayoutJob::simple(crate::i18n::tr(l).to_string(), t.font(font_size), Color32::PLACEHOLDER, wrap);
                job.halign = egui::Align::Center;
                ui.painter().layout_job(job)
            })
            .collect();
        // every tile as tall as the one with the most lines
        let text_h = labels.iter().map(|g| g.size().y).fold(0.0, f32::max);
        (cols, vec2(w, TILE_TOP + TILE_ICON + TILE_ICON_GAP + text_h + TILE_BOTTOM), super::mask_tiles::GAP, labels)
    };
    let rows = tiles.len().div_ceil(cols.max(1));
    let grid_h = rows as f32 * size.y + rows.saturating_sub(1) as f32 * gap;
    let (_, grid_rect) = ui.allocate_space(vec2(avail, grid_h));
    for (i, (kind, label, icon)) in tiles.iter().enumerate() {
        let row = i / cols;
        let col = i % cols;
        let x = grid_rect.left() + col as f32 * (size.x + gap);
        let y = grid_rect.top() + row as f32 * (size.y + gap);
        let w = if col + 1 == cols { (grid_rect.right() - x).max(size.x) } else { size.x };
        let r = Rect::from_min_size(pos2(x, y), vec2(w, size.y));
        let label = crate::i18n::tr(label);
        // (the face goes under the control, so its focus ring stays visible)
        let face = craft::ui::primitives::PaintSlot::reserve(ui.painter());
        let resp = Hit::new(&format!("maskNew:{kind}"), label).show_at(ui, r);
        let painted = craft::ui::primitives::PaintSlot::reserve(ui.painter());
        let pressed = resp.is_pointer_button_down_on();
        let hovered = resp.hovered();
        let fill = if pressed {
            t.pressed
        } else if hovered {
            t.hover
        } else {
            t.inset
        };
        let border = if pressed {
            Stroke::new(1.5, t.button_border)
        } else if hovered {
            Stroke::new(1.0, t.button_border)
        } else {
            Stroke::NONE
        };
        ui.painter().rect(r, CornerRadius::same(4), fill, border, StrokeKind::Inside);
        let ink = if pressed || hovered { t.text } else { t.text_label };
        let icon_center = if compact { r.center() } else { pos2(r.center().x, r.top() + TILE_TOP + TILE_ICON / 2.0) };
        let glyph = if compact { (size.y * 0.70).clamp(11.0, 24.0) } else { TILE_ICON };
        paint(ui.painter(), Rect::from_center_size(icon_center, vec2(glyph, glyph)), *icon, ink);
        if let Some(g) = labels.get(i) {
            let at = pos2(r.center().x, r.top() + TILE_TOP + TILE_ICON + TILE_ICON_GAP);
            register(ui, format!("maskNewLabel:{kind}"), g.rect.translate(at.to_vec2()));
            ui.painter().galley(at, g.clone(), ink);
        }
        face.extend(ui.ctx(), painted.take_after(ui.ctx()));
        let resp = if compact { resp.on_hover_text(label) } else { resp };
        // (fork, issue #500: a right-click on Subject or Object lists the person parts)
        if matches!(*kind, "subject" | "object") {
            super::person_parts_menu::tile_menu(app, &resp, photo, kind);
        }
        if resp.clicked() {
            new_mask(app, ui.ctx(), photo, kind, !resp.by_key());
        }
    }
}

/// A new mask of `kind` on `photo` (a Create New Mask tile, or the floating Masks list's menu), its tool started.
/// `draw`: picked with the pointer, so a gradient is drawn by dragging on the photo (#2311); by keyboard or a screen
/// reader it is placed at once and its handles move with the arrows.
pub(super) fn new_mask(app: &mut LightcraftApp, ctx: &egui::Context, photo: PhotoId, kind: &str, draw: bool) {
    if kind != "people" {
        super::select_people::close(ctx);
    }
    // a gradient picked before and not drawn is put down: another choice here replaces it, or the next drag on the
    // photo would still draw that gradient
    if crate::panels::detail::gradient_tool(&app.ui.tool).is_some() {
        app.ui.tool.clear();
    }
    match kind {
        "people" => super::select_people::open(app, ctx, photo),
        "colorRange" => {
            // an empty colour range; clicking the photo samples it
            let _ = app.run("mask.add", json!({"kind": "colorRange"}));
            app.ui.tool = "colorRange".into();
            app.toast(ctx, crate::i18n::tr("Click a colour in the photo, or drag a box over a range · ⇧ adds more"));
        }
        "object" => start_object(app, ctx, "new"),
        "prompt" => start_describe(app, "new"),
        "brush" => {
            let _ = app.run("tool.brush", json!({"new": true}));
        }
        "linear" | "radial" => {
            let _ = app.run(&format!("tool.{kind}"), if draw { json!({"draw": true}) } else { json!({}) });
        }
        k => {
            let _ = app.run("mask.add", json!({"kind": k}));
        }
    }
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    show_with_favorites(app, ui, id);
    crate::favorites::leave(ui.ctx());
    crate::favorites::apply_pending(app, ui.ctx());
}

fn show_with_favorites(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    // one label column, as wide as the common mask labels, whichever the mask shows (issues #21, #29); the labels of
    // the other mask sliders' longer labels (Refine Edges, Smoothness) shrink and wrap inside it
    crate::widgets::label_column::fix(ui, "masking", || LOCAL.iter().map(|s| s.label).collect());
    show_mask_panel(app, ui, id);
    crate::widgets::label_column::release(ui);
}

fn show_mask_panel(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    super::mask_menus::confirm_window(app, ui.ctx());
    // (room under the pinned list, which the title otherwise gives; tight edge margins so tiles use the full width)
    let top = if d.masks.is_empty() { 0 } else { 8 };
    egui::Frame::NONE.inner_margin(egui::Margin { left: 6, right: 6, top, bottom: 0 }).show(ui, |ui| {
        heading(app, ui);
        ui.add_space(3.0);
        // (People: the fork's Select People, `fork/select-people.md`)
        let tiles: [(&str, &str, Icon); 12] = [
            ("subject", "Subject", Icon::Subject),
            ("background", "Background", Icon::Background),
            ("people", "People", Icon::PeopleParts),
            ("object", "Object", Icon::ObjectSelect),
            ("sky", "Sky", Icon::Sky),
            ("prompt", "Describe", Icon::Describe),
            ("brush", "Brush", Icon::Brush),
            ("linear", "Linear", Icon::Linear),
            ("radial", "Radial", Icon::Radial),
            ("luminanceRange", "Luminance", Icon::Sliders),
            ("colorRange", "Color", Icon::Picker),
            ("depthRange", "Depth", Icon::Stack),
        ];
        // (Object and Describe need the segmentation model: not in a build without it)
        let models = lightcraft_engine::segment::Segmenter::AVAILABLE;
        let tiles: Vec<_> = tiles.into_iter().filter(|(kind, ..)| models || !matches!(*kind, "object" | "prompt")).collect();
        new_mask_tiles(app, ui, id, &tiles);
    });
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 10 }).show(ui, |ui| {
        super::select_people::status_line(app, ui, id);
        describe_field(app, ui, true);
        let status = {
            let seg = &app.session.segmenter;
            // (fork, issue #353: the first mask after a load waits mostly for the models, not the selection)
            if seg.loading_models() {
                Some("Loading the AI models…")
            } else if seg.analyzing() {
                Some("Analyzing the photo for AI masks…")
            } else if seg.busy() {
                Some("Selecting…")
            } else if seg.detail_busy() || app.ui.detail_due.is_some() {
                Some("Refining the mask's detail…")
            } else {
                None
            }
        };
        if let Some(status) = status {
            ui.add_space(4.0);
            let mut cancel_clicked = false;
            ui.horizontal_top(|ui| {
                crate::progress::spinner(ui, 14.0);
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(status)).color(t.text_dim)).wrap());
                if icon_button(ui, "maskSamCancel", Icon::Close, vec2(20.0, 20.0), false, true, "Cancel AI selection").clicked() {
                    cancel_clicked = true;
                }
            });
            if cancel_clicked {
                app.session.segmenter.cancel_all();
                app.ui.detail_due = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        // the model download, while its dialog is closed
        let download = app.session.segmenter.download_status();
        if download.running && app.ui.dialog.is_none() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // the bar takes what the Details button leaves
                let details = ui.spacing().interact_size.x + 30.0;
                sam_download_bar(ui, download.done, download.total, (ui.available_width() - details).max(96.0));
                if text_button(ui, "maskSamDetails", crate::i18n::tr("Details"), false)
                    .on_hover_text(crate::i18n::tr("Model Download Details"))
                    .clicked()
                {
                    app.offer_sam_download(None);
                }
            });
        }
    });
    divider(ui);
    // (fork, issue #329: the user's mask presets)
    super::mask_presets::show(app, ui);
    // (the mask list itself is pinned above the panel's scroll area: `mask_list`, fork issue #401)
    if !d.masks.is_empty() {
        divider(ui);
        egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 8 }).show(ui, |ui| overlay_options(app, ui));
    }
    let Some(mid) = app.session.active_mask else { return };
    let Some(m) = d.masks.iter().find(|m| m.id == mid).cloned() else { return };
    divider(ui);
    // the mode of the next part and a button for each kind of part (Describe… opens its field here)
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 4, bottom: 8 }).show(ui, |ui| {
        super::mask_parts::add_controls(app, ui);
        describe_field(app, ui, false);
    });
    divider(ui);
    egui::Frame::NONE.inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 8 }).show(ui, |ui| {
        super::mask_parts::part_rows(app, ui, &m);
    });
    if super::mask_parts::loose_brush_bar(app, &m) {
        divider(ui);
        brush_settings(app, ui, false);
    }
    if app.ui.tool == "object" {
        divider(ui);
        object_settings(app, ui);
    }
    divider(ui);
    // the Favorites of the Masks tab, and the sliders that can be right-clicked into them: the whole mask's
    crate::favorites::enter(ui.ctx(), app, crate::favorites::Tab::Masks);
    super::mask_favorites::section(app, ui, &m);
    // (fork, issue #501: what follows changes the whole mask; a part's own settings are under its row)
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 4 }).show(ui, |ui| {
        let r = ui.label(egui::RichText::new(crate::i18n::tr("Adjust the Whole Mask")).font(Tokens::role(ui, TypeRole::BodyStrong)));
        register(ui, "heading:wholeMask", r.rect);
    });
    super::mask_effects::effect_row(app, ui, &m);
    // (a draft or gesture belongs to the photo and mask it began on)
    let salt = egui::Id::unique((id, m.id));
    // (Lens Blur has its own block below)
    for s in LOCAL.iter().filter(|s| s.id != "lens_blur") {
        let v = local_get(&m.adjust, s.id);
        let out = slider_salted(ui, s, v, true, None, salt);
        apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
    }
    super::mask_recolor::row(app, ui, &m);
    let out = slider_salted(ui, &AMOUNT, m.adjust.amount, true, None, salt);
    apply_slider_out(app, &AMOUNT, out, |app, v| app.run("mask.adjust", json!({"values": {"amount": v}})));
    let out = slider_salted(ui, &REFINE, m.refine, true, None, salt);
    apply_slider_out(app, &REFINE, out, |app, v| app.run("mask.refine", json!({"value": v})));
    super::decontaminate::slider_row(app, ui, &m);
    divider(ui);
    super::mask_grading::block(app, ui, &m);
    divider(ui);
    lens_blur_block(app, ui, &m);
    ui.add_space(30.0);
}

/// The mask's Lens Blur block (`section:maskLensBlur`): a header that folds it and whose eye
/// switches it off (the values kept), which side of the mask it blurs (`button:maskLensBlurSide-*`),
/// then its Amount, Boost and Transition (`lens_blur*` local adjustments, `mask.adjust`).
fn lens_blur_block(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let a = &m.adjust;
    let open = !app.ui.section_folded("maskLensBlur");
    let (resp, toggled) = crate::widgets::section_header(ui, "maskLensBlur", "Lens Blur", open, Some(!a.lens_blur_off), false);
    if let Some(on) = toggled {
        // switched on with nothing to blur: a visible amount, as the Edit section's Apply does
        let mut v = json!({"lens_blur_off": !on});
        if on && a.lens_blur <= 0.0 {
            v["lens_blur"] = json!(50.0);
        }
        let _ = app.run("mask.adjust", json!({"values": v}));
    } else if resp.clicked() {
        app.ui.toggle_folded("maskLensBlur");
    }
    if !open {
        return;
    }
    ui.add_enabled_ui(!a.lens_blur_off, |ui| {
        egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.stack)).show(ui, |ui| {
            let t = Tokens::get(ui.ctx());
            ui.label(egui::RichText::new(crate::i18n::tr("Blur")).color(t.text_dim).font(Tokens::role(ui, TypeRole::Label)));
            let items = [("Selection", "inside"), ("Outside", "outside")];
            let side = if a.lens_blur_outside { 1 } else { 0 };
            if let Some(i) = crate::widgets::segmented(ui, "maskLensBlurSide", &items, Some(side), 2)
                && i != side
            {
                let mut v = json!({"lens_blur_outside": i == 1});
                if a.lens_blur <= 0.0 {
                    v["lens_blur"] = json!(50.0);
                }
                let _ = app.run("mask.adjust", json!({"values": v}));
            }
        });
        for s in LENS_BLUR {
            let v = local_get(a, s.id);
            // a draft or gesture belongs to the photo and mask it began on
            let out = slider_salted(ui, s, v, true, None, egui::Id::unique((app.session.active(), m.id)));
            apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
        }
    });
}

/// The sliders of a mask's Lens Blur block (key = `LocalAdjustments` field name).
pub(super) const LENS_BLUR: &[ControlSpec] = &[
    spec("lens_blur", "Amount", 0.0, 100.0, 1.0, 0, Track::Plain),
    spec("lens_blur_boost", "Boost", 0.0, 100.0, 1.0, 0, Track::Plain),
    spec("lens_blur_transition", "Transition", 0.0, 100.0, 1.0, 0, Track::Plain),
];

/// Translate fixed action labels, but never mutate or translate user-entered mask names.
pub(super) fn menu_label(source: &str) -> &str {
    crate::i18n::tr(source)
}

/// Overlay colours offered as swatches (the colour of the selected one is used for the tint).
pub const OVERLAY_COLORS: [[u8; 3]; 5] = [[230, 30, 40], [40, 200, 70], [40, 110, 240], [250, 210, 30], [255, 255, 255]];
/// The names of [`OVERLAY_COLORS`], in the same order (View ▸ Mask Overlay lists them).
pub const OVERLAY_COLOR_NAMES: [&str; 5] = ["Red", "Green", "Blue", "Yellow", "White"];

/// How the selected mask is shown: overlay mode, colour, opacity, pins.
fn overlay_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use lightcraft_pipeline::MaskView;
    let t = Tokens::get(ui.ctx());
    let view = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Overlay")).color(t.text_dim));
        let r = crate::widgets::dropdown(ui, "maskOverlayMode", menu_label(view.label()), Tokens::role(ui, TypeRole::Body), t.text_label)
            .on_hover_text(crate::i18n::tr("Mask Overlay Style"));
        if let Some(v) =
            crate::widgets::dropdown_search::menu_pick(&mut *ui, &r, &MaskView::ALL, |v| *v == view, |v| menu_label(v.label()).to_string())
                .and_then(|i| MaskView::ALL.get(i))
        {
            let _ = app.run("view.maskOverlayMode", json!({"mode": v.name()}));
        }
    });
    let colored = matches!(view, MaskView::Color | MaskView::ColorOnBw);
    if colored {
        ui.horizontal(|ui| {
            for c in OVERLAY_COLORS {
                let label = format!("{} #{:02x}{:02x}{:02x}", crate::i18n::tr("Overlay color"), c[0], c[1], c[2]);
                let real = !measuring(ui);
                let (id, rect) = ui.allocate_space(vec2(18.0, 18.0));
                // Palette bytes are encoded sRGB, not linear-light colour values.
                let color = craft::theme::Srgba::rgb(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
                let out = craft::ui::choice::Swatch::new(label, color)
                    .id(id)
                    .tooltip(crate::i18n::tr("Set Overlay Color"))
                    .selected(app.ui.mask_overlay_color == c)
                    .enabled(real)
                    .show_at(ui, rect);
                if real {
                    let name = format!("maskOverlayColor:{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                    crate::widgets::register_response(name, out.response.rect, &out.response);
                }
                if real && ui.is_enabled() && out.clicked {
                    let _ = app.run("view.maskOverlayColor", json!({"color": c}));
                }
            }
        });
    }
    let spec = ControlSpec {
        id: "ui.maskOverlayOpacity",
        label: "Opacity",
        section: Section::Light,
        min: 0.0,
        max: 100.0,
        default: 50.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    let out = slider(ui, &spec, app.ui.mask_overlay_opacity as f64, colored && app.ui.mask_overlay, None);
    if let Some(v) = out.value {
        app.ui.mask_overlay_opacity = v as f32;
    }
    let mut pins = app.ui.mask_pins;
    if check(ui, "check:maskPins", "Show Pins", "", &mut pins) {
        let _ = app.run("view.maskPins", json!({"show": pins}));
    }
    if app.ui.mask_pins {
        super::right::tool_overlay_options(app, ui);
    }
}

/// Controls for a range component: the selected range (two handles over a dark → light bar),
/// Smoothness, and Show Luminance Map; colour ranges get Refine.
pub(super) fn range_controls(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, shape: &MaskShape) {
    let t = Tokens::get(ui.ctx());
    let update = |app: &mut LightcraftApp, shape: MaskShape| {
        let _ = app.run("mask.update", json!({"component": comp, "shape": shape}));
    };
    match shape {
        // (fork, issue #399: an AI part still being found on this photo, or not found on it, says so)
        s if s.is_waiting() || s.seg() == Some(&lightcraft_develop::SegMask::nothing()) => super::rough_mask::unfound(app, ui, s),
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            ui.label(egui::RichText::new(crate::i18n::tr("Select Luminance Range")).color(t.text_dim).font(Tokens::role(ui, TypeRole::Label)));
            let (lo, hi) = (*lo, *hi);
            let w = ui.available_width().min(240.0);
            let (_, rect) = ui.allocate_space(vec2(w, 18.0));
            let resp = Hit::new(&format!("lumRange:{comp}"), crate::i18n::tr("Select Luminance Range"))
                .drag(true)
                .show_at(ui, rect)
                .on_hover_text(crate::i18n::tr("Drag to Set Luminance Range"));
            let p = ui.painter();
            // dark → light ramp, the selected span outlined
            let n = 24;
            for k in 0..n {
                let a = k as f32 / n as f32;
                let r = Rect::from_min_max(
                    pos2(rect.left() + a * w, rect.top() + 4.0),
                    pos2(rect.left() + (a + 1.0 / n as f32) * w + 0.5, rect.bottom() - 4.0),
                );
                let g = (a * 255.0) as u8;
                p.rect_filled(r, 0.0, egui::Color32::from_gray(g));
            }
            let x = |v: f64| rect.left() + v.clamp(0.0, 1.0) as f32 * w;
            p.rect_stroke(
                Rect::from_min_max(pos2(x(lo), rect.top() + 2.0), pos2(x(hi), rect.bottom() - 2.0)),
                2.0,
                Stroke::new(1.5, t.accent),
                egui::StrokeKind::Middle,
            );
            for v in [lo, hi] {
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, egui::Color32::WHITE);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, egui::Color32::from_gray(40)));
            }
            // Choose at the press position, then keep that handle for the entire drag. Testing
            // proximity on every frame can move the opposite endpoint after a fast/crossing drag.
            let handle_id = resp.id.with("luminance-handle");
            let nearer_low = |px: f32| (px - x(lo)).abs() <= (px - x(hi)).abs();
            if resp.drag_started() {
                if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
                    ui.data_mut(|d| d.insert_temp(handle_id, nearer_low(origin.x)));
                }
                let _ = app.run("develop.beginInteraction", json!({"label": "Luminance Range"}));
                ui.data_mut(|d| d.insert_temp(handle_id.with("begun"), true));
            }
            // (a drag's position is the framework's: egui drops its own drag when another button comes up)
            if (resp.dragged() || resp.clicked())
                && let Some(pos) = if resp.dragged() { resp.drag_pos() } else { resp.interact_pointer_pos() }
            {
                let v = (((pos.x - rect.left()) / w) as f64).clamp(0.0, 1.0);
                let low =
                    if resp.dragged() { ui.data(|d| d.get_temp::<bool>(handle_id)).unwrap_or_else(|| nearer_low(pos.x)) } else { nearer_low(pos.x) };
                let (nlo, nhi) = if low { (v.min((hi - 0.01).max(0.0)), hi) } else { (lo, v.max((lo + 0.01).min(1.0))) };
                update(app, MaskShape::LuminanceRange { lo: nlo, hi: nhi, lo_feather: *lo_feather, hi_feather: *hi_feather });
            }
            if resp.drag_ended() && ui.data(|d| d.get_temp::<bool>(handle_id.with("begun"))).is_some() {
                ui.data_mut(|d| {
                    d.remove::<bool>(handle_id);
                    d.remove::<bool>(handle_id.with("begun"));
                });
                let _ = app.run("develop.endInteraction", json!({}));
            }
            // Smoothness: both falloffs at once
            let smooth = ControlSpec {
                id: "smoothness",
                label: "Smoothness",
                section: Section::Light,
                min: 0.0,
                max: 100.0,
                default: 20.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            };
            let cur = ((lo_feather + hi_feather) / 2.0 / 0.5 * 100.0).clamp(0.0, 100.0);
            let out = slider(ui, &smooth, cur, true, None);
            apply_slider_out(app, &smooth, out, |app, v| {
                let f = v / 100.0 * 0.5;
                app.run("mask.update", json!({"component": comp, "shape": MaskShape::LuminanceRange { lo, hi, lo_feather: f, hi_feather: f }}))
            });
            let mut map = app.ui.mask_overlay && app.ui.mask_overlay_mode == "colorOnBw";
            if check(ui, &format!("check:lumMap{comp}"), "Show Luminance Map", "", &mut map) {
                // the luminance map: the photo in black & white with the selected range tinted
                if map {
                    app.ui.luminance_map_restore = Some((app.ui.mask_overlay, app.ui.mask_overlay_mode.clone()));
                    app.ui.mask_overlay = true;
                    app.ui.mask_overlay_mode = "colorOnBw".into();
                } else {
                    let (on, mode) = app.ui.luminance_map_restore.take().unwrap_or((false, "color".into()));
                    app.ui.mask_overlay = on;
                    app.ui.mask_overlay_mode = if mode == "colorOnBw" { "color".into() } else { mode };
                }
            }
        }
        // the classical heuristic draws it: a line says so (no Edge, there is no selection to soften)
        MaskShape::Subject { seg: None, .. } | MaskShape::Sky { seg: None, .. } | MaskShape::Background { seg: None, .. } => {
            super::rough_mask::line(app, ui, shape);
        }
        MaskShape::Object { edge, .. }
        | MaskShape::Prompt { edge, .. }
        | MaskShape::Subject { edge, .. }
        | MaskShape::Sky { edge, .. }
        | MaskShape::Background { edge, .. }
        | MaskShape::People { edge, seg: Some(_), .. } => {
            // Edge: how crisp the selection's border is (−100 hard … 0 as computed … 100 soft)
            let spec = ControlSpec {
                id: "edge",
                label: "Edge",
                section: Section::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                track: Track::Centered,
            };
            let out = slider(ui, &spec, *edge, shape.seg().is_some(), None);
            let base = shape.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                let mut s = base.clone();
                match &mut s {
                    MaskShape::Object { edge, .. }
                    | MaskShape::Prompt { edge, .. }
                    | MaskShape::Subject { edge, .. }
                    | MaskShape::Sky { edge, .. }
                    | MaskShape::Background { edge, .. }
                    | MaskShape::People { edge, .. } => {
                        *edge = v.clamp(-100.0, 100.0);
                    }
                    _ => {}
                }
                app.run("mask.update", json!({"component": comp, "shape": s}))
            });
        }
        MaskShape::ColorRange { samples, refine, tuning } => {
            color_range_controls(app, ui, comp, samples, *refine, *tuning);
        }
        MaskShape::DepthRange { .. } => {
            super::depth_range::controls(app, ui, comp, shape);
        }
        _ => {}
    }
}

/// Controls for a Color Range mask component (fork, issue #491): Pick, Range, and under More: Hue / Saturation /
/// Lightness Range and Edge Softness, with ⌥ view over any slider or while dragging it.
fn color_range_controls(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    comp: usize,
    samples: &[[f64; 3]],
    refine: f64,
    tuning: Option<lightcraft_develop::ColorRangeTuning>,
) {
    use lightcraft_develop::ColorRangeTuning;
    let t = Tokens::get(ui.ctx());
    let mask_id = app.session.active_mask;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!("{} sample{}", samples.len(), if samples.len() == 1 { "" } else { "s" }))
                .color(t.text_dim)
                .font(Tokens::role(ui, TypeRole::Label)),
        );
        let picking = app.ui.tool == "colorRange";
        if text_button(ui, &format!("colorPick{comp}"), crate::i18n::tr("Pick"), picking)
            .on_hover_text(crate::i18n::tr("Click a colour in the photo, or drag a box over a range of colours. ⇧ adds more, up to 5 colours."))
            .clicked()
        {
            app.ui.tool = if picking { String::new() } else { "colorRange".into() };
        }
    });
    let drag_key = egui::Id::unique("lc-mask-cr-drag").with((mask_id, comp));
    let peek_slider = |app: &mut LightcraftApp, ui: &mut egui::Ui, spec: &ControlSpec, value: f64| {
        let top = ui.cursor().top();
        let out = slider(ui, spec, value, true, None);
        let rect = Rect::from_min_max(pos2(ui.max_rect().left(), top), pos2(ui.max_rect().right(), ui.cursor().top()));
        if out.drag_started && !out.reset {
            ui.data_mut(|d| d.insert_temp(drag_key, true));
        }
        if out.drag_stopped || out.reset {
            ui.data_mut(|d| d.remove::<bool>(drag_key));
        }
        let dragging = ui.data(|d| d.get_temp::<bool>(drag_key)).unwrap_or(false);
        if app.ui.alt_held
            && (dragging || ui.rect_contains_pointer(rect))
            && let Some(id) = mask_id
        {
            app.ui.mask_range_peek = Some((id, ui.ctx().cumulative_frame_nr()));
        }
        out
    };
    let range_spec = ControlSpec {
        id: "refine",
        label: "Range",
        section: Section::Color,
        min: 0.0,
        max: 100.0,
        default: 50.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    let out = peek_slider(app, ui, &range_spec, refine);
    let samples_owned = samples.to_vec();
    apply_slider_out(app, &range_spec, out, |app, v| {
        app.run("mask.update", json!({"component": comp, "shape": MaskShape::ColorRange { samples: samples_owned.clone(), refine: v, tuning }}))
    });
    // More: Hue / Saturation / Lightness Range and Edge Softness (shared matcher, issue #491)
    let more_key = format!("maskColorRangeMore:{}:{comp}", mask_id.unwrap_or(0));
    let open = app.ui.flyout_open(&more_key);
    let (_, r) = ui.allocate_space(vec2(60.0, 22.0));
    let resp = Hit::new(&format!("button:maskColorRangeMore:{comp}"), crate::i18n::tr("More")).selected(open).show_at(ui, r);
    let chevron = if open { Icon::ChevronDown } else { Icon::ChevronRight };
    paint(ui.painter(), Rect::from_center_size(pos2(r.left() + 8.0, r.center().y), vec2(14.0, 14.0)), chevron, t.text_label);
    let colour = if resp.hovered() { t.text } else { t.text_label };
    ui.painter().text(
        pos2(r.left() + 20.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        crate::i18n::tr("More"),
        Tokens::role(ui, TypeRole::Label),
        colour,
    );
    if resp.clicked() {
        app.ui.toggle_flyout(&more_key);
    }
    if !open {
        return;
    }
    // A mask made before #491 keeps the old matcher: its sliders would do nothing at 50 and the first move would
    // switch matchers and jump the selection, so it offers the switch as one step instead.
    let Some(tuning) = tuning else {
        ui.add(
            egui::Label::new(
                egui::RichText::new(crate::i18n::tr("This mask uses the old colour matching. Switching changes its selection."))
                    .color(t.text_dim)
                    .font(Tokens::role(ui, TypeRole::Label)),
            )
            .wrap(),
        );
        if text_button(ui, &format!("colorRangeUpgrade{comp}"), "Use New Color Matching", false).clicked() {
            let _ = app.run(
                "mask.update",
                json!({"component": comp, "shape": MaskShape::ColorRange { samples: samples.to_vec(), refine, tuning: Some(ColorRangeTuning::default()) }}),
            );
        }
        return;
    };
    let cur = tuning.sanitized();
    let specs: [(ControlSpec, f64, fn(&mut ColorRangeTuning, f64)); 4] = [
        (
            ControlSpec {
                id: "colorRangeHue",
                label: "Hue Range",
                section: Section::Color,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                track: Track::Rainbow,
            },
            cur.hue_range,
            |t, v| t.hue_range = v,
        ),
        (
            ControlSpec {
                id: "colorRangeSat",
                label: "Saturation Range",
                section: Section::Color,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                track: Track::Gradient { from: "#7a7a7a", to: "#e04a3a" },
            },
            cur.sat_range,
            |t, v| t.sat_range = v,
        ),
        (
            ControlSpec {
                id: "colorRangeLum",
                label: "Lightness Range",
                section: Section::Color,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                track: Track::Gradient { from: "#202020", to: "#f0f0f0" },
            },
            cur.lum_range,
            |t, v| t.lum_range = v,
        ),
        (
            ControlSpec {
                id: "colorRangeSoftness",
                label: "Edge Softness",
                section: Section::Color,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            },
            cur.softness,
            |t, v| t.softness = v,
        ),
    ];
    for (spec, val, set) in specs {
        let out = peek_slider(app, ui, &spec, val);
        let samples_owned = samples.to_vec();
        apply_slider_out(app, &spec, out, |app, v| {
            let mut next = cur;
            set(&mut next, v);
            app.run(
                "mask.update",
                json!({"component": comp, "shape": MaskShape::ColorRange { samples: samples_owned.clone(), refine, tuning: Some(next) }}),
            )
        });
    }
}

/// The ⌥ range view asked for by a Color Range mask's sliders (fork, issue #491).
pub(crate) fn color_range_overlay(app: &LightcraftApp, d: &lightcraft_develop::DevelopSettings, frame: u64) -> Option<lightcraft_pipeline::Overlay> {
    if app.ui.right != crate::state::RightPanel::Masking || !app.ui.alt_held {
        return None;
    }
    let (id, at) = app.ui.mask_range_peek?;
    let fresh = frame.saturating_sub(at) <= 1;
    let exists = d.masks.iter().any(|m| m.id == id && !m.components.is_empty());
    (fresh && exists).then(|| lightcraft_pipeline::Overlay::MaskRange(id.min(u32::from(u16::MAX)) as u16))
}

/// Whether the SAM 3 model is missing in a build that could use it: then the download is
/// offered (with `then` to start afterwards) instead of starting an AI mask.
fn needs_model(app: &mut LightcraftApp, kind: &str, op: &str) -> bool {
    let seg = &app.session.segmenter;
    let missing = lightcraft_engine::segment::Segmenter::AVAILABLE && seg.remote_endpoint().is_none() && seg.dir.is_some() && !seg.installed();
    if missing {
        app.offer_sam_download(Some((kind, op)));
    }
    missing
}

/// Start an Object selection (SAM 3 clicks): a new mask, or a component of the selected one
/// combined by `op`; the photo is analyzed meanwhile (in the background).
pub(crate) fn start_object(app: &mut LightcraftApp, ctx: &egui::Context, op: &str) {
    if needs_model(app, "object", op) {
        return;
    }
    let r = if op == "new" {
        app.run_typed("mask.add", json!({"kind": "object"}))
    } else {
        app.run_typed("mask.addComponent", json!({"op": op, "kind": "object"}))
    };
    match r {
        Ok(_) => {
            app.ui.tool = "object".into();
            let hint = if app.ui.object_click {
                crate::i18n::tr("Click the object to select it · ⌥-click leaves a submask out")
            } else {
                crate::i18n::tr("Drag a box around the object · ⌥-drag takes one away · a click refines")
            };
            app.toast(ctx, hint);
        }
        Err(e) => app.ai_error(ctx, e, Some(("object", op))),
    }
}

/// Start an AI mask of `kind` (object|prompt) combined by `op` (new|add|subtract|intersect),
/// after the model was installed.
pub(crate) fn begin_ai(app: &mut LightcraftApp, kind: &str, op: &str) -> Result<serde_json::Value, String> {
    match kind {
        "object" => {
            let r = if op == "new" {
                app.run("mask.add", json!({"kind": "object"}))
            } else {
                app.run("mask.addComponent", json!({"op": op, "kind": "object"}))
            }?;
            app.ui.tool = "object".into();
            Ok(r)
        }
        _ => {
            app.ui.describe = Some((op.to_string(), String::new()));
            Ok(serde_json::Value::Null)
        }
    }
}

/// Open the Describe field (a new mask, or a component combined by `op`).
pub(crate) fn start_describe(app: &mut LightcraftApp, op: &str) {
    if needs_model(app, "prompt", op) {
        return;
    }
    app.ui.describe = Some((op.to_string(), String::new()));
}

/// The SAM model's download, `width` wide. The label is a percentage once the size is known and
/// just the model's name before, so the bar keeps its height and its accessible name.
pub(crate) fn sam_download_bar(ui: &mut egui::Ui, done: u64, total: u64, width: f32) -> egui::Response {
    let fraction = crate::progress::fraction_of(done, total);
    let label = match fraction {
        Some(f) => format!("SAM 3: {} %", crate::progress::percent(f)),
        None => "SAM 3".to_string(),
    };
    crate::progress::Progress::new(fraction).label(label).width(width).widget("maskSamProgress").show(ui)
}

/// Whether the segmenter has work (loading, analyzing, a request, a detail pass running or waiting
/// to start): nothing new starts then.
fn segmenter_working(analyzing: bool, busy: bool, detail_busy: bool, detail_due: bool) -> bool {
    analyzing || busy || detail_busy || detail_due
}

/// Enter in the Describe field is the Select button: it starts nothing while the segmenter works.
fn enter_submits(working: bool, lost_focus: bool, enter_pressed: bool) -> bool {
    !working && lost_focus && enter_pressed
}

/// The Describe field: type what to select ("sky", "the red car") and press Return.
fn describe_field(app: &mut LightcraftApp, ui: &mut egui::Ui, new_mask: bool) {
    use craft::ui::buttons::Button;
    let Some((op, mut text)) = app.ui.describe.clone() else { return };
    // a new mask's field sits under the tiles; one that combines, under the selected mask
    if (op == "new") != new_mask {
        return;
    }
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.item);
    let prompt = match op.as_str() {
        "subtract" => "Describe what to leave out",
        "intersect" => "Describe what to keep",
        _ => "Describe what to select",
    };
    ui.label(crate::i18n::tr(prompt));
    let mut submit = false;
    let mut cancelled = false;
    // the (translated) Select button is placed first, at the right; the field takes what is left
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let seg = &app.session.segmenter;
        let working = segmenter_working(seg.analyzing(), seg.busy(), seg.detail_busy(), app.ui.detail_due.is_some());
        let go = Button::new(crate::i18n::tr("Select").to_owned())
            .id(egui::Id::unique("button:maskDescribeGo"))
            .size(craft::theme::ControlSize::Sm)
            .loading(working)
            .show(ui);
        if !measuring(ui) {
            crate::widgets::register_response("button:maskDescribeGo", go.response.rect, &go.response);
            if ui.is_enabled() && go.clicked() {
                submit = true;
            }
        }
        let r = crate::text_field::TextField::singleline("maskDescribe", &mut text)
            .hint(crate::i18n::tr("e.g. sky · the red car · car, road"))
            .width(ui.available_width())
            .show(ui);
        if !r.editing && r.ending.is_none() && text.is_empty() {
            crate::text_field::focus_id(ui.ctx(), r.response.id);
        }
        // Enter is the Select button: nothing starts while the segmenter is working
        if enter_submits(working, r.ending.is_some(), r.ending == Some(crate::text_field::Ending::Return)) {
            submit = true;
        }
        cancelled = r.cancelled();
    });
    if cancelled || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.describe = None;
        return;
    }
    app.ui.describe = Some((op.clone(), text.clone()));
    // zoomed in, it looks only in the part of the photo on screen (issue #281)
    let region = crate::panels::detail::describe_area::region_for(app);
    if region.is_some() {
        ui.label(egui::RichText::new(crate::i18n::tr("Limited to the zoomed area")).small().weak());
    }
    if submit && !text.trim().is_empty() {
        let r = if op == "new" {
            app.run_typed("mask.add", json!({"kind": "prompt", "text": text, "region": region}))
        } else {
            app.run_typed("mask.addComponent", json!({"op": op, "kind": "prompt", "text": text, "region": region}))
        };
        match r {
            // the mask appears when the model has found it (a detail pass follows)
            Ok(_) => app.ui.describe = None,
            Err(e) => app.ai_error(ui.ctx(), e, Some(("prompt", op.as_str()))),
        }
    }
}

/// The Object tool's mode (issue #490): Rectangle, a drag draws a box around the object; Click, clicks only. A click
/// adds or leaves out a part in both.
fn object_settings(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 6 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Object")).font(Tokens::role(ui, TypeRole::BodyStrong)));
            if text_button(ui, "objectRectangle", crate::i18n::tr("Rectangle"), !app.ui.object_click)
                .on_hover_text(crate::i18n::tr("Drag a box around the object · ⌥-drag takes one away"))
                .clicked()
            {
                app.ui.object_click = false;
            }
            if text_button(ui, "objectClick", crate::i18n::tr("Click"), app.ui.object_click).clicked() {
                app.ui.object_click = true;
            }
        });
    });
}

/// The brush's bar, `nested` under its part's row. Whether Add or Erase was chosen.
pub(super) fn brush_settings(app: &mut LightcraftApp, ui: &mut egui::Ui, nested: bool) -> bool {
    let mut chose = false;
    let (left, right) = if nested { (8, 0) } else { (24, 22) };
    egui::Frame::NONE.inner_margin(egui::Margin { left, right, top: 6, bottom: 0 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Brush")).font(Tokens::role(ui, TypeRole::BodyStrong)));
            // named by what they do to the mask, in a Subtract part too; a click also puts the brush back on
            if text_button(ui, "brushAdd", crate::i18n::tr("Add"), !app.ui.brush_erase).on_hover_text(crate::i18n::tr("Paint to Add")).clicked() {
                app.ui.brush_erase = false;
                app.ui.tool = "brush".into();
                chose = true;
            }
            if text_button(ui, "brushErase", crate::i18n::tr("Erase"), app.ui.brush_erase).on_hover_text(crate::i18n::tr("Erase From Mask")).clicked()
            {
                app.ui.brush_erase = true;
                app.ui.tool = "brush".into();
                chose = true;
            }
        });
        check(ui, "check:brushAutoMask", "Auto Mask", "Paint only areas like the one under the brush", &mut app.ui.brush_auto_mask);
        check(ui, "check:brushPressure", "Pen Pressure", "A pen's pressure sets the size and flow of the brush", &mut app.ui.brush_pressure);
    });
    // (double-click resets a slider to `default`: Density to full, the others to their minimum)
    for (id, label, min, max, default, get) in [
        ("ui.brushSize", "Size", 1.0, 100.0, 1.0, (app.ui.brush_size * 400.0) as f64),
        ("ui.brushFeather", "Feather", 0.0, 100.0, 0.0, app.ui.brush_feather as f64),
        ("ui.brushFlow", "Flow", 1.0, 100.0, 1.0, app.ui.brush_flow as f64),
        ("ui.brushDensity", "Density", 1.0, 100.0, 100.0, app.ui.brush_density as f64),
    ] {
        let s = ControlSpec { id, label, section: Section::Light, min, max, default, step: 1.0, decimals: 0, track: Track::Plain };
        let out = slider(ui, &s, get, true, None);
        if let Some(v) = out.value {
            match id {
                "ui.brushSize" => app.ui.brush_size = (v / 400.0) as f32,
                "ui.brushFeather" => app.ui.brush_feather = v as f32,
                "ui.brushDensity" => app.ui.brush_density = v as f32,
                _ => app.ui.brush_flow = v as f32,
            }
        }
    }
    chose
}

/// Deletes mask `id` of the active photo (`None`: the active mask).
pub(crate) fn delete_mask(app: &mut LightcraftApp, id: Option<u32>) {
    let params = id.map_or_else(|| json!({}), |id| json!({"id": id}));
    let _ = app.run("mask.delete", params);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detail_pass_counts_as_the_segmenter_working() {
        assert!(segmenter_working(false, false, true, false));
        assert!(segmenter_working(true, false, false, false));
        assert!(segmenter_working(false, true, false, false));
        assert!(!segmenter_working(false, false, false, false));
    }

    #[test]
    fn a_pending_detail_pass_counts_as_the_segmenter_working() {
        // a new prompt finishing before it starts would replace its target, and that mask never refines
        assert!(segmenter_working(false, false, false, true));
    }

    #[test]
    fn enter_in_the_describe_field_starts_nothing_while_the_segmenter_works() {
        assert!(enter_submits(false, true, true));
        assert!(!enter_submits(true, true, true));
        assert!(!enter_submits(false, false, true));
        assert!(!enter_submits(false, true, false));
    }

    /// The grid keeps four 52 pt tiles when the labels fit, and gives a long (translated) label
    /// room by dropping a column rather than drawing it past its tile.
    #[test]
    fn tile_labels_get_the_room_they_need() {
        let short = |size: f32| size * 4.0; // "Luminance"-ish: 42 pt at 10.5
        let long = |size: f32| size * 5.6; // "Background"/"Hintergrund": 59 pt at 10.5, 53 at 9.5
        assert_eq!(tile_layout(224.0, short), (4, 51.0, 10.5));
        // too wide for four at either size: three tiles, wider than 52 so the label fits
        let (n, w, size) = tile_layout(224.0, long);
        assert_eq!((n, size), (3, 10.5));
        assert!(w >= long(10.5) + 2.0 * TILE_PAD && w <= (224.0 - 2.0 * TILE_GAP) / 3.0, "{w}");
        // a smaller label keeps a column: 9.5 pt fits where 10.5 doesn't
        let mid = |size: f32| size * 4.6; // 48.3 at 10.5, 43.7 at 9.5
        assert_eq!(tile_layout(224.0, mid), (4, 51.0, 9.5));
        // a wide panel: tiles stay 52 pt (or as wide as the label)
        assert_eq!(tile_layout(474.0, short).0, 4);
        assert_eq!(tile_layout(474.0, short).1, TILE);
        // far too narrow for any label: two tiles (labels cut short), never a negative width
        let (n, w, _) = tile_layout(60.0, long);
        assert_eq!(n, 2);
        assert!(w >= 24.0);
        assert_eq!(tile_layout(f32::NAN, long).0, 2);
    }
}
