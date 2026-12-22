//! The parts of a mask in the Masking panel (fork feature, issue #26): one Add · Subtract · Intersect control and a
//! button for each kind of part, a row for each part that selects it, with the part's own settings opening under it
//! (issue #501), and the helpers that tell the Brush which part it paints into and what a stroke does to the mask.

use egui::{Rect, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, SegMask};
use serde_json::{Value, json};

use super::super::masking::{brush_settings, kind_label, range_controls, start_describe, start_object};
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{announce_disclosure, announce_selected, icon_button, register, segmented_tips};

/// The name `mask.addComponent` and `mask.component` know a mode by.
pub fn op_name(op: MaskOp) -> &'static str {
    match op {
        MaskOp::Add => "add",
        MaskOp::Subtract => "subtract",
        MaskOp::Intersect => "intersect",
    }
}

fn is_brush(c: &MaskComponent) -> bool {
    matches!(c.shape, MaskShape::Brush { .. })
}

/// The brush part strokes go into: the `selected` part when it is a brush part, else the mask's last one (as
/// `mask.brushStroke` picks it).
pub fn brush_part(m: &Mask, selected: Option<usize>) -> Option<usize> {
    selected.filter(|k| m.components.get(*k).is_some_and(is_brush)).or_else(|| m.components.iter().rposition(is_brush))
}

/// What part `k` does to the mask. The first part is the base, whatever it says.
pub fn part_mode(m: &Mask, k: usize) -> MaskOp {
    if k == 0 { MaskOp::Add } else { m.components.get(k).map(|c| c.op).unwrap_or_default() }
}

/// Whether painting part `k` of `m` does the opposite of what its name says to the mask: coverage in a Subtract part
/// means less of the mask, and Invert (applied by the engine before the part is combined) turns a part around: its own,
/// and on the base part the mask's (Invert Mask turns the base around, the other parts then work on the inverted mask).
pub fn turned_around(m: &Mask, k: usize) -> bool {
    let own = m.components.get(k).is_some_and(|c| c.invert);
    ((part_mode(m, k) == MaskOp::Subtract) != own) != (k == 0 && m.invert)
}

/// Whether a stroke takes coverage away from its brush part, when the user wants to `take_away` from the mask (Erase
/// chosen, or ⌥ held) and the part is `turned_around`. Add and Erase are named by what they do to the mask.
pub fn stroke_erase(take_away: bool, turned_around: bool) -> bool {
    take_away != turned_around
}

/// The part the Brush paints into on the selected mask, and whether it is turned around (not when the stroke starts a
/// part of its own, which is a plain Add part).
pub fn painting_into(app: &LightcraftApp, d: &lightcraft_develop::DevelopSettings) -> (Option<usize>, bool) {
    let Some(m) = app.session.active_mask.and_then(|id| d.masks.iter().find(|m| m.id == id)) else { return (None, false) };
    let k = brush_part(m, app.session.active_part());
    (k, k.is_some_and(|k| turned_around(m, k)))
}

/// Whether the brush's bar (Add · Erase, Auto Mask, size…) goes below the parts: while painting on a mask that has no
/// brush part yet (the first stroke makes one). Otherwise it is a brush part's own settings, under its row.
pub fn loose_brush_bar(app: &LightcraftApp, m: &Mask) -> bool {
    app.ui.tool == "brush" && !m.components.iter().any(is_brush)
}

/// The `tool.brush` command: paint on the selected mask (into its selected brush part), or `new: true` for a mask of
/// its own, `op` for a new brush part, `component` to paint into that part, `erase` to choose Add or Erase.
pub fn start_brush(app: &mut LightcraftApp, p: &Value) -> Result<(), String> {
    // a malformed `component` is refused before anything changes
    let component = match p.get("component").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_u64().and_then(|k| usize::try_from(k).ok()).ok_or("tool.brush: `component` must be a non-negative integer that fits in usize")?,
        ),
    };
    // A new mask and Add/Subtract are selection operations, not the brush's Erase mode. Paint positively into a part
    // with the requested mode.
    let create = if p.get("new").and_then(Value::as_bool) == Some(true) {
        Some(app.run("mask.add", json!({"kind": "brush"})))
    } else {
        p.get("op").map(|op| app.run("mask.addComponent", json!({"kind": "brush", "op": op})))
    };
    if let Some(result) = create {
        result?;
        // a Subtract part starts on Erase (it takes away from the mask), any other on Add
        app.ui.brush_erase = p.get("op").and_then(Value::as_str) == Some("subtract");
        app.ui.mask_overlay = true;
        select_last_part(app);
    }
    if let Some(k) = component {
        let mid = app.session.active_mask.ok_or("tool.brush: no mask selected")?;
        let id = app.session.active().ok_or("tool.brush: no active photo")?;
        let is_brush_part = app
            .session
            .develop_of(id)
            .and_then(|d| d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k)).map(is_brush))
            .unwrap_or(false);
        if !is_brush_part {
            return Err(format!("tool.brush: part {k} of mask {mid} is not a brush part"));
        }
        app.run("mask.select", json!({"id": mid, "component": k}))?;
        app.ui.mask_ui.open.part = Some(k);
        // picking a part starts on Add
        app.ui.brush_erase = false;
    } else if let Some((id, m)) = app.session.active().zip(app.session.active_mask) {
        // the part the strokes go into is the selected one: when another kind of part is selected, that is the last brush part
        let target =
            app.session.develop_of(id).and_then(|d| d.masks.iter().find(|x| x.id == m).and_then(|x| brush_part(x, app.session.active_part())));
        if let Some(k) = target.filter(|k| app.session.active_part() != Some(*k)) {
            app.run("mask.select", json!({"id": m, "component": k}))?;
        }
        if let Some(k) = target {
            app.ui.mask_ui.open.part = Some(k);
        }
    }
    if let Some(erase) = p.get("erase").and_then(Value::as_bool) {
        app.ui.brush_erase = erase;
    }
    app.ui.right = crate::state::RightPanel::Masking;
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.tool = "brush".into();
    Ok(())
}

/// Select the last part of the selected mask (the one just added).
fn select_last_part(app: &mut LightcraftApp) {
    let (Some(id), Some(mid)) = (app.session.active(), app.session.active_mask) else { return };
    let n = app.session.develop_of(id).and_then(|d| d.masks.iter().find(|m| m.id == mid).map(|m| m.components.len())).unwrap_or(0);
    if n > 0 {
        let _ = app.run("mask.select", json!({"id": mid, "component": n - 1}));
    }
}

/// The selected mask's submasks that are selected together (a lone selected one is one).
fn chosen_parts(app: &LightcraftApp) -> Vec<usize> {
    let Some((mid, id)) = app.session.active_mask.zip(app.session.active()) else { return Vec::new() };
    let count = app.session.develop_of(id).and_then(|d| d.masks.iter().find(|m| m.id == mid).map(|m| m.components.len())).unwrap_or(0);
    super::mask_menus::selected_parts(app, mid, count)
}

/// Esc, first step: several selected submasks go back to the last clicked one. Whether it did.
pub fn collapse_selection(app: &mut LightcraftApp) -> bool {
    if app.ui.right != crate::state::RightPanel::Masking {
        return false;
    }
    let Some((mid, k)) = app.session.active_mask.zip(app.session.active_part()).filter(|_| chosen_parts(app).len() > 1) else { return false };
    super::mask_menus::remember(app, mid, vec![k]);
    true
}

/// Esc, one step: leave the part (keeping its mask) when the brush is off. Whether it did.
pub fn leave_part(app: &mut LightcraftApp) -> bool {
    if app.ui.right != crate::state::RightPanel::Masking || app.session.active_part().is_none() {
        return false;
    }
    match app.session.active_mask {
        Some(id) => app.run("mask.select", json!({"id": id})).is_ok(),
        None => false,
    }
}

/// Delete: the selected submasks of the selected mask, else the mask. Whether anything was selected to delete.
pub fn delete_selected(app: &mut LightcraftApp) -> bool {
    if let Some(k) = app.session.active_part() {
        let chosen = chosen_parts(app);
        if chosen.len() > 1 {
            let _ = app.run("mask.component", json!({"components": chosen, "action": "delete"}));
            app.ui.mask_ui.parts.clear();
            return true;
        }
        let selected_is_brush = app.session.active_mask.zip(app.session.active()).and_then(|(mid, id)| {
            app.session.develop_of(id).and_then(|d| d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k)).map(is_brush))
        });
        let _ = app.run("mask.component", json!({"component": k, "action": "delete"}));
        if selected_is_brush == Some(true) {
            app.ui.tool.clear();
        }
        return true;
    }
    if app.session.active_mask.is_some() {
        // (also forgets whether O hid its overlay: `delete_mask`)
        crate::panels::masking::delete_mask(app, None);
        return true;
    }
    false
}

/// The kinds of part, each a button: id, label, icon. The Create New Mask tiles (`masking.rs`) have these kinds too, and People.
const KINDS: [(&str, &str, Icon); 11] = [
    ("object", "Object", Icon::ObjectSelect),
    ("prompt", "Describe…", Icon::Describe),
    ("subject", "Subject", Icon::Subject),
    ("sky", "Sky", Icon::Sky),
    ("background", "Background", Icon::Background),
    ("brush", "Brush", Icon::Brush),
    ("linear", "Linear Gradient", Icon::Linear),
    ("radial", "Radial Gradient", Icon::Radial),
    ("luminanceRange", "Luminance Range", Icon::Sliders),
    ("colorRange", "Color Range", Icon::Picker),
    ("depthRange", "Depth Range", Icon::Stack),
];

/// Under the selected mask: Add · Subtract · Intersect for the next part, and a button for each kind of part.
pub fn add_controls(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let ops = [(MaskOp::Add, "Add"), (MaskOp::Subtract, "Subtract"), (MaskOp::Intersect, "Intersect")];
    let items: Vec<(&str, &str)> = ops.iter().map(|(op, label)| (*label, op_name(*op))).collect();
    let active = ops.iter().position(|(op, _)| *op == app.ui.mask_op);
    ui.add_space(4.0);
    if let Some(i) = segmented_tips(ui, "maskMode", &items, &["Add Next Submask", "Subtract Next Submask", "Intersect Next Submask"], active, 3)
        && let Some((op, _)) = ops.get(i)
    {
        app.ui.mask_op = *op;
    }
    ui.add_space(4.0);
    let op = app.ui.mask_op;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
        for (kind, label, icon) in KINDS {
            let tip = crate::i18n::tr(label);
            if icon_button(ui, &format!("maskPart:{kind}"), icon, vec2(28.0, 28.0), false, true, tip).clicked() {
                add_part(app, ui.ctx(), kind, op);
            }
        }
    });
}

pub(in crate::panels) fn add_part(app: &mut LightcraftApp, ctx: &egui::Context, kind: &str, op: MaskOp) {
    let name = op_name(op);
    // a gradient picked before and not drawn is put down, or the next drag on the photo would draw it
    if crate::panels::detail::gradient_tool(&app.ui.tool).is_some() {
        app.ui.tool.clear();
    }
    match kind {
        "object" => start_object(app, ctx, name),
        "prompt" => start_describe(app, name),
        "brush" => {
            let _ = app.run("tool.brush", json!({"op": name}));
        }
        k => {
            if app.run("mask.addComponent", json!({"op": name, "kind": k})).is_ok() {
                select_last_part(app);
                // a gradient or range has no brush to paint with
                if app.ui.tool == "brush" {
                    app.ui.tool.clear();
                }
            }
        }
    }
}

/// A submask just added from a menu starts its tool as picking its row would (a gradient its handles, a colour range
/// the picker): the Brush and Object start theirs when they are added.
pub(in crate::panels) fn start_tool(app: &mut LightcraftApp, mask: u32, kind: &str) {
    if !matches!(kind, "linear" | "radial" | "colorRange" | "luminanceRange" | "depthRange") {
        return;
    }
    let last = app
        .session
        .active()
        .and_then(|id| app.session.develop_of(id))
        .and_then(|d| d.masks.iter().find(|m| m.id == mask).map(|m| m.components.len()));
    let shape = app
        .session
        .active()
        .and_then(|id| app.session.develop_of(id))
        .and_then(|d| d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.last().map(|c| c.shape.clone())));
    if let Some((k, shape)) = last.and_then(|n| n.checked_sub(1)).zip(shape) {
        pick_part(app, mask, k, &shape);
    }
}

/// The tool a part brings back when it is picked: a brush part the Brush, a gradient its handles on the photo (the
/// default tool drags them), a colour range the picker, an Object selection its clicks; the others their own
/// controls in the panel.
fn tool_of(shape: &MaskShape) -> &'static str {
    match shape {
        MaskShape::Brush { .. } => "brush",
        MaskShape::Linear { .. } => "linear",
        MaskShape::Radial { .. } => "radial",
        MaskShape::ColorRange { .. } => "colorRange",
        MaskShape::Object { .. } => "object",
        _ => "",
    }
}

/// Pick part `k` of mask `mask`: it is selected and its tool comes back (a brush part's on Add).
fn pick_part(app: &mut LightcraftApp, mask: u32, k: usize, shape: &MaskShape) {
    let _ = app.run("mask.select", json!({"id": mask, "component": k}));
    // (also when it was the picked one already, folded by its arrow)
    app.ui.mask_ui.open.part = Some(k);
    // the mode control shows the selected part's mode
    let mode =
        app.session.active().and_then(|id| app.session.develop_of(id)).and_then(|d| d.masks.iter().find(|m| m.id == mask).map(|m| part_mode(m, k)));
    if let Some(mode) = mode {
        app.ui.mask_op = mode;
    }
    match tool_of(shape) {
        "brush" => {
            let _ = app.run("tool.brush", json!({"component": k}));
        }
        tool => {
            app.ui.tool = tool.into();
            app.ui.right = crate::state::RightPanel::Masking;
            app.ui.view = crate::state::ViewMode::Detail;
        }
    }
}

/// Width of the mode, Invert and Delete buttons at the right of a part's row.
const MODE_W: f32 = 36.0;
const BUTTON_W: f32 = 22.0;
const ROW_H: f32 = 28.0;
/// At the left of a part's row: the disclosure arrow, the sign badge, the kind's icon, then the name.
const ARROW_W: f32 = 14.0;
const BADGE: f32 = 14.0;
const ICON_LEFT: f32 = 32.0;
const NAME_LEFT: f32 = 52.0;
/// Where the open part's settings start, and the accent line at their left.
const NEST_LEFT: i8 = 22;
const LINE_LEFT: f32 = 18.0;
const LINE_W: f32 = 2.0;

/// The part whose settings are open under its row (one at a time). It follows the picked part; the row's arrow (or
/// Left / Right) folds and unfolds without changing the pick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpenPart {
    pub part: Option<usize>,
    /// What `part` was last settled against.
    seen: Option<Seen>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    photo: Option<PhotoId>,
    mask: u32,
    count: usize,
    picked: Option<usize>,
}

/// The open part of mask `m`, after a new pick (by a click, a key, a command or a part added) opened its part. With no
/// part picked on a mask just shown: the part the brush paints into while painting, else a lone part, else none.
fn open_part(app: &mut LightcraftApp, m: &Mask) -> Option<usize> {
    let now = Seen { photo: app.session.active(), mask: m.id, count: m.components.len(), picked: app.session.active_part() };
    let open = app.ui.mask_ui.open;
    if open.seen == Some(now) {
        return open.part;
    }
    let same_list = open.seen.is_some_and(|s| (s.photo, s.mask, s.count) == (now.photo, now.mask, now.count));
    let part = match now.picked {
        Some(k) => Some(k),
        // (Esc left the part: what is open stays open)
        None if same_list => open.part,
        None if app.ui.tool == "brush" => brush_part(m, None),
        None => (now.count == 1).then_some(0),
    };
    app.ui.mask_ui.open = OpenPart { part, seen: Some(now) };
    part
}

/// Whether a part has settings of its own to open: what the brush bar, `range_controls` and its lines draw.
fn has_settings(app: &LightcraftApp, shape: &MaskShape) -> bool {
    if shape.is_waiting() || shape.seg() == Some(&SegMask::nothing()) {
        return true;
    }
    match shape {
        // only the line saying the mask is rough, in a build that has SAM 3
        MaskShape::Subject { seg: None, .. } | MaskShape::Sky { seg: None, .. } | MaskShape::Background { seg: None, .. } => {
            lightcraft_engine::segment::Segmenter::AVAILABLE && app.session.is_rough_ai_mask(shape)
        }
        MaskShape::Brush { .. }
        | MaskShape::LuminanceRange { .. }
        | MaskShape::DepthRange { .. }
        | MaskShape::ColorRange { .. }
        | MaskShape::Object { .. }
        | MaskShape::Prompt { .. }
        | MaskShape::Subject { .. }
        | MaskShape::Sky { .. }
        | MaskShape::Background { .. } => true,
        MaskShape::People { seg, .. } => seg.is_some(),
        _ => false,
    }
}

pub(crate) fn row_id(mask: u32, k: usize) -> egui::Id {
    egui::Id::unique(("maskPartRow", mask, k))
}

/// On a focused part row: Right opens it, Left folds it, Up / Down move to the neighbouring row (no wrapping).
fn row_keys(app: &mut LightcraftApp, ctx: &egui::Context, m: &Mask, i: usize, foldable: bool) {
    use egui::{Key, Modifiers};
    let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
    ctx.memory_mut(|mem| mem.set_focus_lock_filter(row_id(m.id, i), filter));
    let [up, down, left, right] =
        ctx.input_mut(|input| [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight].map(|k| input.consume_key(Modifiers::NONE, k)));
    if right && foldable {
        app.ui.mask_ui.open.part = Some(i);
        ctx.request_repaint();
    }
    if left && app.ui.mask_ui.open.part == Some(i) {
        app.ui.mask_ui.open.part = None;
        ctx.request_repaint();
    }
    let next = if up {
        i.checked_sub(1)
    } else if down {
        Some(i + 1).filter(|k| *k < m.components.len())
    } else {
        None
    };
    if let Some(k) = next {
        ctx.memory_mut(|mem| mem.request_focus(row_id(m.id, k)));
        ctx.request_repaint();
    }
}

/// The sign of what a part does to the mask: + Add, − Subtract, ∩ Intersect, each in its colour.
fn sign_badge(p: &egui::Painter, t: &Tokens, rect: Rect, op: MaskOp) {
    let col = match op {
        MaskOp::Add => t.mask_add,
        MaskOp::Subtract => t.mask_subtract,
        MaskOp::Intersect => t.mask_intersect,
    };
    p.rect(rect, 3.0, col.gamma_multiply(0.22), Stroke::new(1.0, col), egui::StrokeKind::Inside);
    paint_mode(p, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), op, t.text);
}

/// The parts of mask `m`, a row each: the whole row is a button (hover highlight, the selected part lit like a selected
/// mask), a click selects the part and brings its tool back, double-click renames. At the left of a row with settings,
/// the arrow that opens them under it; at the right the part's mode (a dropdown showing its icon), Invert and Delete.
pub fn part_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    let t = Tokens::get(ui.ctx());
    let selected = app.session.active_part();
    let chosen = super::mask_menus::selected_parts(app, m.id, m.components.len());
    let open = open_part(app, m);
    ui.spacing_mut().item_spacing.y = 2.0;
    // one text size for every row: the largest (down to a little smaller) at which all the names fit
    let room_of = |i: usize| (ui.available_width() - NAME_LEFT - (BUTTON_W * 2.0 + if i > 0 { MODE_W } else { 0.0 } + 8.0)).max(0.0);
    let names: Vec<String> = (0..m.components.len()).map(|i| lightcraft_engine::cmd::mask_names::submask_name(m, i)).collect();
    let rows: Vec<(&str, f32)> = names.iter().enumerate().map(|(i, n)| (n.as_str(), room_of(i))).collect();
    let size = super::mask_name::common_size(ui.painter(), &rows, &t.font(13.0), super::mask_name::LIST_FLOOR);
    for (i, c) in m.components.iter().enumerate() {
        let (_, icon) = kind_label(&c.shape);
        let label = lightcraft_engine::cmd::mask_names::submask_name(m, i);
        // the name wraps to more lines rather than being cut short, the row growing with it (merge of 2026-12-01)
        let room = BUTTON_W * 2.0 + if i > 0 { MODE_W } else { 0.0 } + 8.0;
        let g = name_galley(ui.painter(), &label, egui::FontId { size, ..t.font(13.0) }, t.text, (ui.available_width() - NAME_LEFT - room).max(1.0));
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H.max(g.size().y + 10.0)), Sense::hover());
        // (an id of its own: the open settings above must not move the keyboard focus to another row)
        let resp = ui.interact(r, row_id(m.id, i), Sense::click());
        let sel = selected == Some(i) || chosen.contains(&i);
        let foldable = has_settings(app, &c.shape);
        let is_open = foldable && open == Some(i);
        if foldable {
            announce_disclosure(&resp, true, is_open, &label);
            ui.ctx().accesskit_node_builder(resp.id, |node| node.set_selected(sel));
        } else {
            announce_selected(&resp, label.clone(), sel);
        }
        register(ui, format!("component:{i}"), r);
        // the pointer on a part's row shows the whole mask's overlay, to see where it is (the overlay rule:
        // `panels::detail::overlay_mask`)
        if ui.rect_contains_pointer(r) {
            app.ui.mask_hover = app.session.active().map(|photo| (photo, m.id));
        }
        let hot = sel || resp.hovered() || ui.rect_contains_pointer(r);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        ui.painter().rect_filled(
            r,
            4.0,
            if sel {
                t.tool_active
            } else if hot {
                t.hover.gamma_multiply(0.7)
            } else {
                t.inset
            },
        );
        if resp.has_focus() {
            ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
            row_keys(app, ui.ctx(), m, i, foldable);
        }
        sign_badge(
            ui.painter(),
            &t,
            Rect::from_min_size(r.min + vec2(ARROW_W + 2.0, (r.height() - BADGE) / 2.0), vec2(BADGE, BADGE)),
            part_mode(m, i),
        );
        paint(ui.painter(), Rect::from_min_size(r.min + vec2(ICON_LEFT, (r.height() - 16.0) / 2.0), vec2(16.0, 16.0)), icon, t.text_label);
        // while renamed, the name is a field in the label's own place; the rest of the row stays
        let name_at = pos2(r.left() + NAME_LEFT, r.center().y - g.size().y / 2.0);
        if renaming_part(app, m, i) {
            let label_rect = Rect::from_min_size(name_at, vec2((ui.available_width() - NAME_LEFT - room).max(1.0), g.size().y));
            rename_field(app, ui, m, i, c, label_rect, egui::FontId { size, ..t.font(13.0) });
        } else {
            ui.painter().galley(name_at, g, t.text);
        }
        // (an AI part says which model made it)
        let resp = match super::selection_model::part_tip(&c.shape) {
            Some(tip) => resp.on_hover_text(tip),
            None => resp,
        };
        let mut used = false;
        if foldable {
            let ar = Rect::from_min_size(r.min, vec2(ARROW_W + 1.0, r.height()));
            register(ui, format!("partFold:{i}"), ar);
            let arrow = ui.interact(ar, row_id(m.id, i).with("fold"), Sense::click());
            announce_disclosure(&arrow, true, is_open, crate::i18n::tr_format!("{name} settings", name = label));
            let chevron = Rect::from_center_size(ar.center(), vec2(12.0, 12.0));
            let glyph = if is_open { Icon::ChevronDown } else { Icon::ChevronRight };
            paint(ui.painter(), chevron, glyph, if arrow.hovered() || arrow.has_focus() { t.text } else { t.text_dim });
            if arrow.clicked() {
                app.ui.mask_ui.open.part = (!is_open).then_some(i);
                ui.ctx().request_repaint();
                used = true;
            }
        }
        used |= part_buttons(app, ui, m, i, c, r, hot);
        if resp.clicked() && !used {
            let mods = ui.input(|input| input.modifiers);
            click_part(app, m, i, mods);
        }
        if resp.double_clicked() {
            app.ui.renaming_component = Some((m.id, i, label.clone()));
        }
        crate::widgets::context_menu(&resp, |ui| {
            // the menu acts on every selected submask when this row is one of them, else on this one
            let chosen = super::mask_menus::selected_parts(app, m.id, m.components.len());
            let targets = if chosen.contains(&i) { chosen } else { vec![i] };
            super::mask_menus::part_menu(app, ui, m, &targets);
        });
        if is_open {
            settings(app, ui, m, i, c, r.left());
        }
    }
    // a click on the empty space under the list goes back to one submask, as Esc does
    let (rest, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::click());
    register(ui, "partsEmpty", rest);
    if resp.clicked() {
        collapse_selection(app);
    }
}

/// A part's name laid out to wrap within `max` points (a word too long for a line breaks inside it): never cut short.
fn name_galley(painter: &egui::Painter, text: &str, font: egui::FontId, color: egui::Color32, max: f32) -> std::sync::Arc<egui::Galley> {
    painter.layout(text.to_string(), font, color, max)
}

/// The open part's own settings, indented under its row with an accent line at their left. Using a control that takes a
/// tool (Add, Erase, Pick) also picks the part, so the tool works on it.
fn settings(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask, i: usize, c: &MaskComponent, left: f32) {
    let t = Tokens::get(ui.ctx());
    let tool = app.ui.tool.clone();
    let nest = egui::Frame::NONE.inner_margin(egui::Margin { left: NEST_LEFT, right: 0, top: 2, bottom: 4 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if is_brush(c) {
            let chose = ui.push_id(("part-brush", i), |ui| brush_settings(app, ui, true)).inner;
            if chose && app.session.active_part() != Some(i) {
                let erase = app.ui.brush_erase;
                pick_part(app, m.id, i, &c.shape);
                app.ui.brush_erase = erase;
            }
        } else {
            crate::widgets::in_repeated_row(ui, i, |ui| range_controls(app, ui, i, &c.shape));
            if app.ui.tool != tool && !app.ui.tool.is_empty() && app.session.active_part() != Some(i) {
                let _ = app.run("mask.select", json!({"id": m.id, "component": i}));
            }
        }
    });
    let r = nest.response.rect;
    register(ui, format!("partSettings:{i}"), r);
    let line = Rect::from_min_max(pos2(left + LINE_LEFT, r.top()), pos2(left + LINE_LEFT + LINE_W, r.bottom()));
    ui.painter().rect_filled(line, 0.0, t.accent);
}

/// The Invert button of the selected mask's row `r` in the Masks list, left of the eye (`button:maskInvert`).
pub fn mask_invert_button(app: &mut LightcraftApp, ui: &mut egui::Ui, r: Rect, mask: u32, inverted: bool) {
    let t = Tokens::get(ui.ctx());
    let br = Rect::from_center_size(egui::pos2(r.right() - 40.0, r.center().y), vec2(22.0, 22.0));
    register(ui, "button:maskInvert", br);
    let resp = ui.interact(br, egui::Id::unique(("maskInvert", mask)), Sense::click());
    announce_selected(&resp, crate::i18n::tr("Invert mask"), inverted);
    if inverted {
        ui.painter().rect(br, 3.0, t.pressed, egui::Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
    }
    paint(ui.painter(), br.shrink(3.0), Icon::Invert, if resp.hovered() || inverted { t.text } else { t.text_dim });
    if resp.on_hover_text(crate::i18n::tr("Invert mask")).clicked() {
        let _ = app.run("mask.invert", json!({"id": mask}));
    }
}

/// The glyph of a mode: + Add, − Subtract, ∩ Intersect (drawn, the font has no ∩).
pub fn paint_mode(p: &egui::Painter, rect: Rect, op: MaskOp, col: egui::Color32) {
    match op {
        MaskOp::Add => paint(p, rect.shrink(4.0), Icon::Plus, col),
        MaskOp::Subtract => paint(p, rect.shrink(4.0), Icon::Minus, col),
        MaskOp::Intersect => {
            let (c, r) = (rect.center() + vec2(0.0, 1.0), 4.0);
            let mut pts = vec![c + vec2(-r, r)];
            pts.extend((0..=12).map(|i| {
                let a = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                c + vec2(r * a.cos(), r * a.sin())
            }));
            pts.push(c + vec2(r, r));
            p.add(egui::Shape::line(pts, egui::Stroke::new(1.5, col)));
        }
    }
}

/// Whether part `i` of mask `m` is being renamed.
pub(in crate::panels) fn renaming_part(app: &LightcraftApp, m: &Mask, i: usize) -> bool {
    app.ui.renaming_component.as_ref().is_some_and(|(id, k, _)| *id == m.id && *k == i)
}

/// The inline rename field of part `i`, in the place of its name `label` (a rect as wide as the room the name has, in
/// `font`): the row around it is drawn as always. As in every list a name that is empty or another part's of this mask
/// is refused with the reason. Does nothing unless the part is being renamed.
pub(in crate::panels) fn rename_field(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    m: &Mask,
    i: usize,
    c: &MaskComponent,
    label: Rect,
    font: egui::FontId,
) {
    let mask = m.id;
    let Some((_, _, mut name)) = app.ui.renaming_component.clone().filter(|(id, k, _)| *id == mask && *k == i) else { return };
    let others = m.components.iter().enumerate().filter(|(j, _)| *j != i).filter_map(|(_, o)| o.name.as_deref());
    let verdict = crate::inline_rename::verdict(&name, others);
    // (a part without a name of its own shows a generated one: typing that back names nothing)
    let unchanged =
        Some(name.trim()) == c.name.as_deref() || (c.name.is_none() && name.trim() == lightcraft_engine::cmd::mask_names::submask_name(m, i));
    let outcome = crate::inline_rename::edit_label(ui, &format!("field:componentRename:{mask}:{i}"), &mut name, label, font, &verdict, unchanged);
    let params = json!({"id": mask, "component": i, "action": "rename"});
    crate::inline_rename::finish_with(app, ui.ctx(), outcome, "mask.component", params, "name", name, |app, name| {
        app.ui.renaming_component = name.map(|n| (mask, i, n));
    });
}

/// The buttons at the right of part `i`'s row `r`: the mode dropdown (not on the base part, which is always Add),
/// Invert and Delete; lit on the selected or hovered row (`hot`), dim on the others. Whether one was pressed (the
/// row must not also be picked).
fn part_buttons(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask, i: usize, c: &MaskComponent, r: Rect, hot: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let mut used = false;
    let mut x = r.right() - 4.0;
    let dim = if hot { t.text } else { t.text_dim };
    let mut button = |ui: &mut egui::Ui,
                      id: String,
                      name: &str,
                      tip: &str,
                      w: f32,
                      active: bool,
                      draw: &dyn Fn(&egui::Painter, Rect, egui::Color32)|
     -> egui::Response {
        let br = Rect::from_min_size(egui::pos2(x - w, r.center().y - 11.0), vec2(w, 22.0));
        x -= w + 2.0;
        register(ui, id.clone(), br);
        let resp = ui.interact(br, egui::Id::unique((id.as_str(), m.id)), Sense::click());
        announce_selected(&resp, crate::i18n::tr(name), active);
        let resp = resp.on_hover_text(crate::i18n::tr(tip));
        if active {
            ui.painter().rect(br, 3.0, t.pressed, egui::Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(br, 3.0, t.hover);
        }
        draw(ui.painter(), br, if resp.hovered() || active { t.text } else { dim });
        resp
    };
    if button(ui, format!("partDelete:{i}"), "Delete Submask", "Delete Submask", BUTTON_W, false, &|p, br, col| {
        paint(p, br.shrink(3.0), Icon::Trash, col)
    })
    .clicked()
    {
        let _ = app.run("mask.component", json!({"id": m.id, "component": i, "action": "delete"}));
        app.ui.mask_ui.parts.clear();
        used = true;
    }
    if button(
        ui,
        format!("partInvert:{i}"),
        "Invert Submask",
        if c.invert { "Stop Inverting Submask" } else { "Invert Submask" },
        BUTTON_W,
        c.invert,
        &|p, br, col| paint(p, br.shrink(3.0), Icon::Invert, col),
    )
    .clicked()
    {
        let _ = app.run("mask.component", json!({"id": m.id, "component": i, "action": "invert"}));
        used = true;
    }
    if i > 0 {
        let now = part_mode(m, i);
        let dropdown = button(ui, format!("partMode:{i}"), "Submask Mode", "Change Submask Mode", MODE_W, false, &|p, br, col| {
            paint_mode(p, Rect::from_min_size(br.min, vec2(22.0, br.height())), now, col);
            paint(p, Rect::from_center_size(egui::pos2(br.right() - 8.0, br.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, col);
        });
        used |= dropdown.clicked();
        egui::Popup::menu(&dropdown).show(|ui| {
            for (op, name) in [(MaskOp::Add, "Add"), (MaskOp::Subtract, "Subtract"), (MaskOp::Intersect, "Intersect")] {
                let (row, resp) = ui.allocate_exact_size(vec2(130.0, 24.0), Sense::click());
                register(ui, format!("partMode:{i}:{}", op_name(op)), row);
                if resp.hovered() || op == now {
                    ui.painter().rect_filled(row, 3.0, if resp.hovered() { t.hover } else { t.pressed });
                }
                paint_mode(ui.painter(), Rect::from_min_size(row.min, vec2(24.0, 24.0)), op, t.text);
                ui.painter().text(
                    egui::pos2(row.left() + 28.0, row.center().y),
                    egui::Align2::LEFT_CENTER,
                    crate::i18n::tr(name),
                    t.font(12.5),
                    t.text,
                );
                if resp.clicked() {
                    if op != now {
                        let _ = app.run("mask.component", json!({"id": m.id, "component": i, "action": "op", "op": op_name(op)}));
                        app.ui.mask_op = op;
                    }
                    ui.close();
                }
            }
        });
    }
    used
}

/// A click on submask `k` of `m`: ⌘ adds it to the selection or takes it out, ⇧ selects the run from the selected
/// one, a plain click selects it alone and brings its tool back.
pub(in crate::panels) fn click_part(app: &mut LightcraftApp, m: &Mask, k: usize, mods: egui::Modifiers) {
    let Some(shape) = m.components.get(k).map(|c| &c.shape) else { return };
    let chosen = super::mask_menus::selected_parts(app, m.id, m.components.len());
    if mods.command {
        let mut parts = chosen;
        if let Some(at) = parts.iter().position(|j| *j == k) {
            parts.remove(at);
            match parts.last().copied() {
                Some(last) => super::mask_menus::select_parts(app, m.id, parts, last),
                None => {
                    let _ = app.run("mask.select", json!({"id": m.id}));
                    super::mask_menus::remember(app, m.id, Vec::new());
                }
            }
        } else {
            parts.push(k);
            pick_part(app, m.id, k, shape);
            super::mask_menus::remember(app, m.id, parts);
        }
    } else if mods.shift {
        let anchor = app.session.active_part().unwrap_or(k);
        let parts: Vec<usize> = (anchor.min(k)..=anchor.max(k)).collect();
        super::mask_menus::select_parts(app, m.id, parts, k);
    } else {
        pick_part(app, m.id, k, shape);
        super::mask_menus::remember(app, m.id, vec![k]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(op: MaskOp, brush: bool) -> MaskComponent {
        let shape = if brush { MaskShape::Brush { strokes: vec![] } } else { MaskShape::subject() };
        MaskComponent { name: None, op, invert: false, shape }
    }

    #[test]
    fn add_and_erase_are_named_by_what_they_do_to_the_mask() {
        let with_part =
            |op, invert| Mask { components: vec![part(MaskOp::Add, true), MaskComponent { invert, ..part(op, true) }], ..Default::default() };
        let turned = |op, invert| turned_around(&with_part(op, invert), 1);
        // an Add part: Add paints it, Erase takes paint out
        assert!(!stroke_erase(false, turned(MaskOp::Add, false)));
        assert!(stroke_erase(true, turned(MaskOp::Add, false)));
        // a Subtract part: painting it removes the mask, so Add takes paint out of the part and Erase paints it
        assert!(stroke_erase(false, turned(MaskOp::Subtract, false)));
        assert!(!stroke_erase(true, turned(MaskOp::Subtract, false)));
        // Invert turns every part around, and a Subtract part back
        assert!(stroke_erase(false, turned(MaskOp::Add, true)));
        assert!(!stroke_erase(false, turned(MaskOp::Subtract, true)));
        // the first part is the base: Add, whatever it says
        let base = Mask { components: vec![part(MaskOp::Subtract, true)], ..Default::default() };
        assert!(!turned_around(&base, 0));
    }

    #[test]
    fn invert_mask_turns_only_the_base_part_around() {
        // Invert Mask turns the base around; the later parts act on the inverted mask, so Add is still Add there
        let m = Mask {
            invert: true,
            components: vec![part(MaskOp::Add, false), part(MaskOp::Add, true), part(MaskOp::Subtract, true)],
            ..Default::default()
        };
        assert!(!turned_around(&m, 1) && turned_around(&m, 2), "later parts keep their meaning");
        // a brush that is the base: its coverage is what the inverted mask leaves out
        let base = Mask { invert: true, components: vec![part(MaskOp::Add, true)], ..Default::default() };
        assert!(turned_around(&base, 0));
    }

    #[test]
    fn the_brush_paints_into_the_selected_brush_part_else_the_last_one() {
        let m = Mask { components: vec![part(MaskOp::Add, true), part(MaskOp::Subtract, false), part(MaskOp::Subtract, true)], ..Default::default() };
        assert_eq!(brush_part(&m, None), Some(2));
        assert_eq!(brush_part(&m, Some(0)), Some(0));
        assert_eq!(brush_part(&m, Some(1)), Some(2), "a part that is not a brush part is not painted into");
        assert_eq!(brush_part(&m, Some(7)), Some(2));
        let none = Mask { components: vec![part(MaskOp::Add, false)], ..Default::default() };
        assert_eq!(brush_part(&none, None), None);
    }

    #[test]
    fn the_first_part_is_the_base_whatever_it_says() {
        let m = Mask { components: vec![part(MaskOp::Subtract, true), part(MaskOp::Subtract, true)], ..Default::default() };
        assert_eq!(part_mode(&m, 0), MaskOp::Add);
        assert_eq!(part_mode(&m, 1), MaskOp::Subtract);
    }
}
