//! egui widgets the fork's own panels use beside the Craft framework's controls (the official app ported its panels and
//! dropped these): combo boxes, submenus, focus rings, draggable icon buttons and the section header with Solo Mode.

use egui::{CornerRadius, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::combo::ComboBox;
use super::{announce_disclosure, register, split_key_hint};
use crate::icons::{Icon, paint};
use crate::theme::Tokens;

/// Standard dropdown chevrons, including settings, import/export and rule editors.
pub fn combo_box(id: impl egui::AsIdSalt) -> ComboBox<'static> {
    ComboBox::from_id_salt(id)
        .icon(|ui, rect, visuals, _| {
            paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), Icon::ChevronDown, visuals.fg_stroke.color);
        })
        .popup_style(list_style.into())
}

/// Name a dropdown for screen readers. egui 0.37's `ComboBox::from_id_salt` publishes only the
/// selected text as the node's value, so an otherwise unlabelled combo has no accessible name and
/// the strict kittest check rejects it. Call this on the response returned by `show_ui`.
pub fn name_combo(response: &egui::Response, label: &str) {
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, response.enabled(), label));
}

/// A dropdown's list and its submenus: items without the resting border of a button, as egui's
/// own menus draw them. An unhovered item gives up its border's width of padding, so with one it
/// grew 2 points when hovered, and the longest name of a list sized to it wrapped (#2354).
fn list_style(style: &mut egui::Style) {
    style.visuals.widgets.inactive.bg_stroke = Stroke::NONE;
}

/// Keep egui's submenu interaction and layout, using our vector chevron instead of a font glyph.
pub fn menu_button<'a, R>(ui: &mut Ui, atoms: impl egui::IntoAtoms<'a>, contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<Option<R>> {
    if !egui::containers::menu::is_in_menu(ui) {
        return ui.menu_button(atoms, contents);
    }
    let button = egui::Button::new(atoms.into_atoms()).right_text("    ");
    let (response, inner) = egui::containers::menu::SubMenuButton::from_button(button).ui(ui, contents);
    let center = pos2(response.rect.right() - ui.spacing().button_padding.x - 8.0, response.rect.center().y);
    paint(ui.painter(), Rect::from_center_size(center, vec2(16.0, 16.0)), Icon::ChevronRight, ui.style().interact(&response).fg_stroke.color);
    egui::InnerResponse::new(inner.map(|r| r.inner), response)
}

/// Draws `add`, a part made of egui's own widgets, inside a body the framework measures before it shows it (a dialog, a
/// settings page). The measuring run takes the room the part took last time instead of drawing it: a disabled copy of
/// its widgets there would take the keyboard focus from the real ones. `key` names the part.
pub(crate) fn raw_part(ui: &mut Ui, key: &str, add: impl FnOnce(&mut Ui)) {
    let id = egui::Id::unique(("lc-raw-part", key));
    if super::measuring(ui) {
        match ui.data(|d| d.get_temp::<egui::Vec2>(id)) {
            Some(size) => {
                ui.allocate_space(size);
            }
            // (never shown: nothing in it has the focus yet)
            None => add(ui),
        }
        return;
    }
    let size = ui.vertical(add).response.rect.size();
    let before = ui.data_mut(|d| {
        let before = d.get_temp::<egui::Vec2>(id);
        d.insert_temp(id, size);
        before
    });
    if before.is_none_or(|before| (before - size).length() > 0.5) {
        ui.ctx().request_repaint();
    }
}

/// The keyboard-focus ring, drawn on top of whatever the control paints so a focused control reads
/// as focused whether it is idle, hovered or selected. It is drawn inside `rect`, so it survives a
/// painter clipped to the control.
pub fn focus_ring(p: &egui::Painter, rect: Rect, t: &Tokens) {
    p.rect_stroke(rect, CornerRadius::same(4), focus_stroke(t), StrokeKind::Inside);
}

/// The stroke of every focus ring: 2 px in the accent colour.
pub fn focus_stroke(t: &Tokens) -> Stroke {
    Stroke::new(2.0, t.accent)
}

/// Closed menus whose rows are widgets named `prefix…`: (prefix, the menu's open flag, the pass it was drawn
/// closed in).
#[derive(Clone, Default)]
struct Openers(Vec<(String, egui::Id, u64)>);

fn openers_id() -> egui::Id {
    egui::Id::unique("lc-menu-openers")
}

/// Says a menu drawn closed this pass holds the widgets whose ids start with `prefix`, and that setting the bool
/// `open` in the context's temp data opens it. `ui.clickWidget` on such a widget opens the menu first.
pub(crate) fn register_opener(ctx: &egui::Context, prefix: String, open: egui::Id) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Openers>(openers_id()).0;
        list.retain(|(p, ..)| *p != prefix);
        list.push((prefix, open, pass));
    });
}

/// Open the closed menu holding widget `id`, if one was drawn in the last passes. True when one opened (the widget
/// shows after the next pass).
pub(crate) fn open_menu_for(ctx: &egui::Context, id: &str) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Openers>(openers_id()).0;
        let Some(i) = list.iter().position(|(p, _, seen)| id.starts_with(p.as_str()) && seen.saturating_add(2) >= pass) else {
            return false;
        };
        let (_, open, _) = list.remove(i);
        d.insert_temp(open, true);
        true
    })
}

/// [`super::announce`] for one that is on or off (a toggle, a selected row or swatch).
pub(crate) fn announce_selected(resp: &egui::Response, name: impl Into<String>, selected: bool) {
    let name = name.into();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, resp.enabled(), selected, name.clone()));
}

/// A screen reader's increment / decrement (VoiceOver: Ctrl-Option-Up / Down) as `(increment, decrement)`.
pub(crate) fn accessibility_nudge(ui: &Ui, resp: &Response) -> (bool, bool) {
    ui.input(|i| {
        i.events.iter().fold((false, false), |(inc, dec), e| match e {
            egui::Event::AccessKitActionRequest(r) if r.target_node == resp.id.accesskit_id() => {
                (inc || r.action == egui::accesskit::Action::Increment, dec || r.action == egui::accesskit::Action::Decrement)
            }
            _ => (inc, dec),
        })
    })
}

/// What [`section_header_solo`] reports.
pub struct SectionHeader {
    pub resp: Response,
    /// The eye was clicked: the section's new on / off state.
    pub eye: Option<bool>,
    /// The Solo Mode button was clicked.
    pub solo_clicked: bool,
}

/// [`super::section_header`] with the Solo Mode button (`solo`: whether the mode is on, `None` for no button) beside the
/// eye. The button is lit while the mode is on; both show while the pointer is on the header.
pub fn section_header_solo(ui: &mut Ui, id: &str, title: &str, open: bool, enabled: Option<bool>, solo: Option<bool>) -> SectionHeader {
    let title = crate::i18n::tr(title);
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    // (also dragged: the Edit panel's sections move by their headings; the framework's `HitArea` takes no drags)
    // (an id of its own, not the next automatic one: what is drawn above it changes as the panel scrolls, and the keyboard
    // focus would be lost with the old id)
    let (_, r) = ui.allocate_space(vec2(w, 52.0));
    let resp = ui.interact(r, ui.scope_id().with(("section-header", id)), Sense::click_and_drag());
    announce_disclosure(&resp, true, open, title);
    register(ui, format!("section:{id}"), r);
    let p = ui.painter();
    if ui.rect_contains_pointer(r) {
        p.rect_filled(r, 0.0, t.chrome.gamma_multiply(1.06));
    }
    let chev = Rect::from_center_size(pos2(r.left() + 30.0, r.center().y), vec2(16.0, 16.0));
    paint(p, chev, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.text_label);
    p.text(pos2(r.left() + 44.0, r.center().y), egui::Align2::LEFT_CENTER, title, t.semibold(14.0), t.text);
    let mut toggled = None;
    // shown while the pointer is anywhere on the header: `resp.hovered()` turns false as soon as the
    // pointer is over the eye itself (the eye is on top), which hid the eye before it could be
    // clicked (issue #316)
    let pointer_on_header = ui.rect_contains_pointer(r);
    if let Some(on) = enabled
        && (pointer_on_header || !on)
    {
        let eye = Rect::from_center_size(pos2(r.right() - 34.0, r.center().y), vec2(18.0, 18.0));
        let er = ui.interact(eye, ui.scope_id().with(("eye", id)), Sense::click());
        announce_selected(&er, crate::i18n::tr("Show / hide"), on);
        register(ui, format!("sectionEye:{id}"), eye);
        paint(ui.painter(), eye, Icon::Eye, if on { t.icon } else { t.text_disabled });
        if !on {
            ui.painter().line_segment([eye.left_bottom(), eye.right_top()], Stroke::new(1.5, t.text_disabled));
        }
        let er = er.on_hover_text(crate::i18n::tr(if on { "Turn Section Off" } else { "Turn Section On" }));
        if er.clicked() {
            toggled = Some(!on);
        }
    }
    let mut solo_clicked = false;
    if let Some(on) = solo
        && (pointer_on_header || on)
    {
        let btn = Rect::from_center_size(pos2(r.right() - 58.0, r.center().y), vec2(18.0, 18.0));
        let sr = ui.interact(btn, ui.scope_id().with(("solo", id)), Sense::click());
        announce_selected(&sr, crate::i18n::tr("Solo Mode"), on);
        register(ui, format!("sectionSolo:{id}"), btn);
        let p = ui.painter();
        if on {
            p.rect_filled(btn.expand(2.0), 4.0, t.tool_active);
        } else if sr.hovered() {
            p.rect_filled(btn.expand(2.0), 4.0, t.hover.gamma_multiply(0.7));
        }
        paint(p, btn, Icon::Solo, if on { t.pick } else { t.icon });
        solo_clicked = sr.on_hover_text(crate::i18n::tr(if on { "Turn Solo Mode Off" } else { "Turn Solo Mode On" })).clicked();
    }
    // egui keeps the first hover text of a layer open while the pointer stays inside its widget, so the header's
    // is not asked for while the pointer is on the eye or the Solo button: theirs shows instead
    let on_buttons = ui.input(|i| i.pointer.hover_pos()).is_some_and(|at| {
        [r.right() - 34.0, r.right() - 58.0].iter().any(|x| Rect::from_center_size(pos2(*x, r.center().y), vec2(22.0, 22.0)).contains(at))
    });
    let resp = if on_buttons { resp } else { resp.on_hover_text(crate::panels::left::disclosure_name(open, title)) };
    SectionHeader { resp, eye: toggled, solo_clicked }
}

/// The accessible name for an icon-only control whose tooltip is `tip`, and the one place the key
/// hint leaves it. The name is the bare label, because a screen reader reads it every time it
/// lands on the control; the hint goes into the description (macOS `AXHelp`, read after a pause).
/// Sighted users keep the whole tooltip. Call it before `on_hover_text`, which would otherwise make
/// the description the whole tooltip.
fn accessible_label<'a>(resp: &egui::Response, tip: &'a str) -> &'a str {
    let (label, hint) = split_key_hint(tip);
    if let Some(hint) = hint {
        resp.ctx.accesskit_node_builder(resp.id, |node| node.set_description(hint.to_string()));
    }
    label
}

/// [`super::icon_button`] that can also be dragged (`draggable`, also when it is not enabled), and drawn `dimmed` (as a
/// disabled one is) while it still takes clicks.
#[allow(clippy::too_many_arguments)]
pub fn icon_button_sense(
    ui: &mut Ui,
    id: &str,
    icon: Icon,
    size: egui::Vec2,
    active: bool,
    enabled: bool,
    dimmed: bool,
    tooltip: &str,
    draggable: bool,
) -> Response {
    let tooltip = crate::i18n::tr(tooltip);
    let t = Tokens::get(ui.ctx());
    let sense = match (enabled, draggable) {
        (true, true) => Sense::click_and_drag(),
        (true, false) => Sense::click(),
        (false, true) => Sense::drag(),
        (false, false) => Sense::hover(),
    };
    let (r, resp) = ui.allocate_exact_size(size, sense);
    let name = accessible_label(&resp, tooltip);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, active, name));
    super::register_response(format!("icon:{id}"), r, &resp);
    if !draggable {
        // (a draggable icon's own menu has this row too, see `tool_strip_order::menu`)
        crate::keybinds::context::attach(&resp, &format!("icon:{id}"));
    }
    let p = ui.painter();
    let sq = Rect::from_center_size(r.center(), vec2(32.0f32.min(size.x), 32.0f32.min(size.y)));
    if active {
        p.rect_filled(sq, 4.0, t.tool_active);
    } else if resp.hovered() && enabled {
        p.rect_filled(sq, 4.0, t.hover.gamma_multiply(0.7));
    }
    let c = if !enabled || dimmed {
        t.text_disabled
    } else if active {
        t.pick
    } else if resp.hovered() {
        t.text
    } else {
        t.icon
    };
    let glyph = (size.x.min(size.y) * 0.62).min(22.0);
    paint(p, Rect::from_center_size(r.center(), vec2(glyph, glyph)), icon, c);
    if !tooltip.is_empty() { resp.on_hover_text(tooltip) } else { resp }
}
