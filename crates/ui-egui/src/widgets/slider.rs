//! LightCraft's develop slider row in this fork's own design: the name, a track with ticks and a teardrop thumb, and
//! the value, on one line (`label_column` keeps the columns in place). The official app draws the Craft framework's
//! `SliderField` here; this file keeps its functions ([`slider_row`], [`field`], [`slider_salted`] and the rest) so
//! the panels call either design the same way. Gestures: a drag or click on the track, Shift for a fine drag, a
//! click on the value to type one (Return applies, Escape restores), a drag on the value to scrub it, a double-click
//! on the name or the thumb to reset, the vertical arrows of a hovered or focused row (Shift: five nudges), sideways
//! and armed wheel nudges, Escape to abandon a drag, and a right-click for the tab's Favorites.

use craft::behavior::{CancelReason, EditEvent, EditEvents, GestureId, Mixed};
use egui::{Align2, Color32, Rect, Response, Sense, Stroke, Ui, pos2, vec2};
use lightcraft_develop::{ControlSpec, KelvinScale};

use super::{
    accessibility_nudge, label_column, lerp, measuring, note_slider_focus, nudged, register, shown_value, take_escape, track_stops, typed_value,
    wheel_nudges,
};
use crate::theme::Tokens;

/// What a slider did this pass.
#[derive(Default, Debug, Clone, Copy)]
pub struct SliderOut {
    /// The value to show and store now: a drag's or scrub's live value, a typed or stepped one, or the value an
    /// abandoned drag restores.
    pub value: Option<f64>,
    /// A gesture began: an undo step opens (a whole change in one go both begins and stops).
    pub drag_started: bool,
    /// The gesture ended with its value: the undo step closes.
    pub drag_stopped: bool,
    /// The gesture was abandoned (Escape during a drag): what it changed goes back.
    pub cancelled: bool,
    /// A double-click reset the control to its default (`value` holds it). Also a whole change.
    pub reset: bool,
}

/// The crop angle: the one control whose value reads `+1.40°` (a sign, two decimals, the degree sign) and that is also
/// registered as `cropAngleField`.
const CROP_ANGLE: &str = "crop.angle";

/// How far a scrub of the crop angle's value moves it per point, in degrees.
const ANGLE_SCRUB: f64 = 0.05;

/// The instruction a slider's value gives on hover and to screen readers.
pub(crate) const VALUE_HINT: &str = "Click to type a value, drag to change it";

/// One slider row: its control, the value shown, and what tells its state apart.
pub(crate) struct Row<'a> {
    pub spec: &'a ControlSpec,
    pub value: f64,
    pub enabled: bool,
    /// A caption in place of the control's own label ("Straighten" for the crop angle).
    pub label: Option<&'a str>,
    /// Keeps a typed draft or a gesture with what it edits (the photo): a new owner starts afresh.
    pub salt: egui::Id,
    /// The key what the row draws is recorded under (`inspect::recorded`), for a panel whose callers read it.
    pub record: Option<egui::Id>,
}

/// What [`field`] showed, as the framework's edit events.
pub(crate) struct Shown {
    pub events: EditEvents<f64>,
    /// The track's widget id, for adapters that route keys to a row themselves.
    pub track: Option<egui::Id>,
}

/// [`slider`], its state kept apart per `salt` (the photo it edits).
pub(crate) fn slider_salted(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label: Option<&str>, salt: egui::Id) -> SliderOut {
    slider_row(ui, &Row { spec, value, enabled, label, salt, record: None })
}

/// [`slider_salted`] with the Kelvin temperature's track on `kelvin` (Settings ▸ Interface ▸ Temp slider scale);
/// every other control's track is linear whatever it is.
pub(crate) fn slider_on(
    ui: &mut Ui,
    spec: &ControlSpec,
    value: f64,
    enabled: bool,
    label: Option<&str>,
    salt: egui::Id,
    kelvin: KelvinScale,
) -> SliderOut {
    show(ui, &Row { spec, value, enabled, label, salt, record: None }, None, kelvin).0
}

/// [`slider`] for a full [`Row`].
pub(crate) fn slider_row(ui: &mut Ui, row: &Row<'_>) -> SliderOut {
    match row.record {
        Some(key) => craft::ui::runtime::inspect::record(ui, key, |ui| show(ui, row, None, KelvinScale::default())).0.0,
        None => show(ui, row, None, KelvinScale::default()).0,
    }
}

/// [`slider_salted`] that paints `short` and is heard by its control's own label: the Channel Mixer draws "Red",
/// "Green" and "Blue" under each output's sub-title, and a screen reader hears "Blue from Red" (issue #2158).
pub(crate) fn slider_short(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, short: &str, salt: egui::Id) -> SliderOut {
    let spoken = crate::i18n::tr(spec.label).to_owned();
    show(ui, &Row { spec, value, enabled, label: Some(short), salt, record: None }, Some(&spoken), KelvinScale::default()).0
}

/// A drag in progress: its number and the value it began from.
#[derive(Clone, Copy, Default)]
struct Gesture {
    number: u64,
    before: f64,
}

/// [`slider_row`] with what it did as the framework's edit events, for the panels that apply those.
pub(crate) fn field(ui: &mut Ui, row: &Row<'_>) -> Shown {
    field_on(ui, row, None, KelvinScale::default())
}

/// [`field`] heard as `spoken` (the row's own caption without one), with the Kelvin temperature's track on `kelvin`.
pub(crate) fn field_on(ui: &mut Ui, row: &Row<'_>, spoken: Option<&str>, kelvin: KelvinScale) -> Shown {
    let (out, id) = show(ui, row, spoken, kelvin);
    let mut events = EditEvents::new();
    let key = id.with("edit-gesture");
    let after = out.value.unwrap_or(row.value);
    if out.cancelled {
        if let Some(g) = ui.data_mut(|d| d.remove_temp::<Gesture>(key)) {
            events.push(EditEvent::cancel(GestureId::new(g.number), CancelReason::Escape, Some(Mixed::Same(g.before))));
        }
    } else if out.reset || (out.drag_started && out.drag_stopped) {
        ui.data_mut(|d| d.remove::<Gesture>(key));
        if after != row.value {
            events.push(EditEvent::set(Mixed::Same(row.value), after, row.spec.label.into(), None));
        }
    } else {
        if out.drag_started {
            let g = Gesture { number: ui.ctx().cumulative_pass_nr(), before: row.value };
            ui.data_mut(|d| d.insert_temp(key, g));
            events.push(EditEvent::begin(GestureId::new(g.number), Mixed::Same(g.before), row.spec.label.into(), None));
        }
        if let Some(g) = ui.data(|d| d.get_temp::<Gesture>(key)) {
            let gesture = GestureId::new(g.number);
            if out.drag_stopped {
                ui.data_mut(|d| d.remove::<Gesture>(key));
                events.push(EditEvent::commit(gesture, Mixed::Same(g.before), after));
            } else if let Some(value) = out.value {
                events.push(EditEvent::update(gesture, value));
            }
        }
    }
    Shown { events, track: Some(id) }
}

/// A nudge's edit that has been pushed but not yet seen in the row: the value before it, the pass that pushed it, and
/// the frame that spoke the new value (set once the row shows it). The marker stays until that frame completes, so a
/// discarded pass and its retry, which share a frame, both carry the live flag.
#[derive(Clone, Copy)]
struct Announce {
    before: f64,
    pass: u64,
    announced: Option<u64>,
}

/// A pointer-over-the-value nudge waiting for the pass that draws its row: the control's name (the same on every
/// photo, unlike the readout's id) and the steps (Shift is five) the arrow presses of one input batch add up to.
#[derive(Clone)]
struct ValueNudge {
    control: String,
    steps: i32,
}

fn value_nudge_key() -> egui::Id {
    egui::Id::unique("lc-hover-value-nudge")
}

/// The name a control shares its hover target with: white balance has a raw row and a rendered-photo row, and a nudge
/// queued over one belongs to the other after the photo changes.
fn hover_target(control: &str) -> &str {
    match control {
        "wb.tempRel" => "wb.temp",
        "wb.tintRel" => "wb.tint",
        other => other,
    }
}

fn same_target(a: &str, b: &str) -> bool {
    hover_target(a) == hover_target(b)
}

/// Queues `steps` for the control named `control`; later calls in the same batch add up.
pub(crate) fn queue_value_nudge(ctx: &egui::Context, control: &str, steps: i32) {
    ctx.data_mut(|data| {
        let key = value_nudge_key();
        let steps = match data.get_temp::<ValueNudge>(key) {
            Some(old) if same_target(&old.control, control) => old.steps.saturating_add(steps),
            _ => steps,
        };
        data.insert_temp(key, ValueNudge { control: control.to_owned(), steps });
    });
}

/// Forgets a waiting nudge.
pub(crate) fn drop_value_nudge(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<ValueNudge>(value_nudge_key()));
}

/// Whether a nudge is waiting to be applied.
pub(crate) fn value_nudge_pending(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<ValueNudge>(value_nudge_key()).is_some())
}

/// Takes the waiting nudge when it is for the control named `control`.
fn take_value_nudge(ctx: &egui::Context, control: &str) -> Option<i32> {
    ctx.data_mut(|data| {
        let key = value_nudge_key();
        let pending = data.get_temp::<ValueNudge>(key).filter(|pending| same_target(&pending.control, control))?;
        data.remove::<ValueNudge>(key);
        Some(pending.steps)
    })
}

/// The track's ticks and groove, coloured when the control's track is.
fn paint_track(ui: &Ui, rect: Rect, spec: &ControlSpec, t: &Tokens) {
    let p = ui.painter();
    let y = rect.center().y;
    // tick marks above the groove: about eleven, the middle one taller on a slider that goes both ways
    let tick_c = lerp(t.chrome, t.text_label, 0.45);
    let bipolar = spec.min < 0.0 && spec.max > 0.0;
    for i in 0..=10 {
        let x = (rect.left() + rect.width() * i as f32 / 10.0).round() + 0.5;
        let tall = bipolar && i == 5;
        let top = y - if tall { 12.0 } else { 10.0 };
        p.line_segment([pos2(x, top), pos2(x, y - 7.0)], Stroke::new(1.0, tick_c));
    }
    // the groove: thin, dark, recessed, rounded ends, a darker top edge
    let groove = Rect::from_min_max(pos2(rect.left(), y - 2.5), pos2(rect.right(), y + 2.5));
    let dark = lerp(t.chrome, Color32::BLACK, 0.55);
    p.rect_filled(groove.expand2(vec2(0.5, 0.5)), 3.0, lerp(t.chrome, Color32::WHITE, 0.07));
    let coloured = track_stops(&spec.track);
    if let Some(stops) = &coloured {
        // gradient inside the groove: segments between stops
        let inner = groove.shrink2(vec2(0.0, 0.5));
        let n = stops.len().max(2) - 1;
        let steps = 48;
        for i in 0..steps {
            let (a, b) = (i as f32 / steps as f32, (i + 1) as f32 / steps as f32);
            let seg = (a * n as f32).floor() as usize;
            let local = a * n as f32 - seg as f32;
            let c = lerp(stops[seg.min(n)], stops[(seg + 1).min(n)], local);
            let x0 = inner.left() + inner.width() * a;
            let x1 = inner.left() + inner.width() * b;
            let r = if i == 0 {
                egui::CornerRadius { nw: 2, sw: 2, ne: 0, se: 0 }
            } else if i == steps - 1 {
                egui::CornerRadius { nw: 0, sw: 0, ne: 2, se: 2 }
            } else {
                egui::CornerRadius::ZERO
            };
            p.rect_filled(Rect::from_min_max(pos2(x0, inner.top()), pos2(x1 + 0.5, inner.bottom())), r, c);
        }
    } else {
        p.rect_filled(groove, 2.5, dark);
    }
    // inner shadow: a darker line along the top edge (lighter over a gradient, so its colours
    // stay as vivid as on the old track)
    let shade = if coloured.is_some() { 70 } else { 150 };
    p.line_segment(
        [pos2(groove.left() + 2.0, groove.top() + 0.5), pos2(groove.right() - 2.0, groove.top() + 0.5)],
        Stroke::new(1.0, Color32::from_black_alpha(shade)),
    );
}

/// The thumb: a small teardrop pointing up, softly shaded, its round body on the groove at `c`.
fn paint_thumb(p: &egui::Painter, c: egui::Pos2, fill: Color32, enabled: bool) {
    let r = 5.5_f32;
    let centre = pos2(c.x, c.y + 2.0);
    let tip_d = 10.0_f32;
    let alpha = (r / tip_d).acos();
    let mut pts = vec![pos2(c.x, centre.y - tip_d)];
    // the arc from the right tangent point round the bottom to the left one (angles from straight up)
    let (a0, a1) = (alpha, std::f32::consts::TAU - alpha);
    let n = 16;
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        pts.push(pos2(centre.x + r * a.sin(), centre.y - r * a.cos()));
    }
    let shadow: Vec<_> = pts.iter().map(|q| *q + vec2(0.0, 1.0)).collect();
    p.add(egui::Shape::convex_polygon(shadow, Color32::from_black_alpha(90), Stroke::NONE));
    p.add(egui::Shape::convex_polygon(pts, fill, Stroke::new(1.0, lerp(fill, Color32::BLACK, 0.45))));
    // soft highlight on the upper body
    let hi = if enabled { 0.35 } else { 0.15 };
    p.circle_filled(pos2(centre.x - 1.2, centre.y - 1.6), 2.2, lerp(fill, Color32::WHITE, hi).gamma_multiply(0.6));
}

/// The width of the label column of a row `w` wide whose widest label is `wanted`.
fn label_width(w: f32, wanted: f32) -> f32 {
    (wanted + 2.0).clamp(52.0, (w * 0.41).max(52.0))
}

/// The room left and right of a slider row's columns.
pub(super) const SLIDER_PAD: f32 = 10.0;

/// The row's three columns: the label (left-aligned in a fixed column, or right-aligned against the track), the track,
/// the value (right-aligned). `base_h` is the height of a normal row; a taller one keeps the track's offset from its middle.
pub(super) fn slider_columns(row: Rect, base_h: f32, wanted_label_w: f32, wanted_value_w: f32) -> (Rect, Rect, Rect) {
    let w = row.width();
    let pad = SLIDER_PAD;
    let value_w = (wanted_value_w + 2.0).clamp(24.0, (w * 0.3).max(24.0));
    let label_w = label_width(w, wanted_label_w);
    let gap = 7.0;
    let top = row.top();
    let h = row.height();
    let label = Rect::from_min_size(pos2(row.left() + pad, top), vec2(label_w, h));
    let value = Rect::from_min_max(pos2(row.right() - pad - value_w, top), pos2(row.right() - pad, top + h));
    let track_l = label.right() + gap;
    let track_r = (value.left() - gap).max(track_l + 20.0);
    // a little below the middle (0.62 of a normal row); a row grown for a two-line label keeps the same offset
    let cy = top + h * 0.5 + base_h * 0.12;
    let track = Rect::from_min_max(pos2(track_l, cy - 8.0), pos2(track_r, cy + 8.0));
    (label, track, value)
}

/// The size of a slider's label.
pub(crate) const LABEL_FONT: f32 = 12.5;

/// The size of the value figure.
const VALUE_FONT: f32 = 14.5;

/// The value as the row shows it: the crop angle has its degree sign.
fn readout(spec: &ControlSpec, v: f64) -> String {
    let shown = shown_value(spec, v);
    if spec.id == CROP_ANGLE { shown + "°" } else { shown }
}

/// The width of the widest text `spec` can show as its value (the ends of its range, every digit as a zero).
fn widest_value_width(ui: &Ui, spec: &ControlSpec, font: &egui::FontId) -> f32 {
    let mut widest = 0.0_f32;
    for v in [spec.min, spec.max, spec.default] {
        let text: String = readout(spec, v).chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        widest = widest.max(ui.painter().layout_no_wrap(text, font.clone(), Color32::WHITE).size().x);
    }
    widest
}

/// The widest width (points) of a column among the sliders of the enclosing `Ui` this frame or the last, so the
/// rows' columns line up.
fn shared_column_width(ui: &Ui, name: &str, own: f32) -> f32 {
    // (the rows of a repeated list are scopes of their own, but share the list's columns)
    let scope = repeated_row(ui).map_or_else(|| ui.scope_id(), |(_, outer)| outer);
    let key = scope.with(name);
    let frame = ui.ctx().cumulative_pass_nr();
    let (f, prev, cur): (u64, f32, f32) = ui.data(|d| d.get_temp(key)).unwrap_or((frame, 0.0, 0.0));
    let (prev, cur) = if f == frame { (prev, cur) } else { (cur, 0.0) };
    let cur = cur.max(own);
    ui.data_mut(|d| d.insert_temp(key, (frame, prev, cur)));
    prev.max(cur)
}

/// `text` shortened with an ellipsis to fit `max_w`.
fn fit_text(ui: &Ui, text: &str, font: &egui::FontId, max_w: f32) -> String {
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars.iter().take(mid).collect::<String>() + "\u{2026}";
        if width(&cand) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars.iter().take(lo).collect::<String>() + "\u{2026}"
}

/// The slider a click or drag armed for vertical wheel edits, if any.
fn wheel_slider_key() -> egui::Id {
    egui::Id::unique("lightcraft-wheel-slider")
}

/// Pointer travel (points, sideways from the press) that turns a press on a slider's value into a
/// scrub rather than a click that types a value.
const SCRUB_START: f32 = 3.0;

/// Which slider the vertical wheel edits: clicking or dragging a slider arms it (and disarms the others), leaving
/// its row or its focus disarms it. Returns whether this slider is armed, and whether the pointer is in its row.
fn update_wheel_arming(ui: &mut Ui, id: egui::Id, resp: &egui::Response, row: Rect, enabled: bool) -> (bool, bool) {
    // Keyboard focus survives leaving the row; vertical wheel edits need a fresh click or drag
    // in it (at most one slider is armed: `wheel_slider_key`).
    let wheel_id = id.with("wheel-rem");
    let mut wheel_armed = ui.data(|d| d.get_temp::<egui::Id>(wheel_slider_key())) == Some(id);
    let pointer_in_row = ui.rect_contains_pointer(row);
    // Every move this frame counts, not only where the pointer ended up: a slow frame (a slider
    // drag, soft proofing) can merge leaving the row and coming back into one.
    let left_row = wheel_armed
        && ui.input(|i| {
            i.events.iter().any(|e| match e {
                egui::Event::PointerMoved(p) => !row.contains(*p),
                egui::Event::PointerGone => true,
                _ => false,
            })
        });
    // Tab reaching the slider selects it for arrow keys, not vertical wheel edits.
    if enabled && resp.gained_focus() {
        note_slider_focus(ui.ctx(), id);
    }
    let selected = enabled && (resp.clicked() || resp.drag_started());
    if selected {
        resp.request_focus();
        note_slider_focus(ui.ctx(), id);
    }
    // A drag that leaves the row disarms too (it keeps dragging: that needs no wheel selection),
    // and one that only starts once the pointer is outside doesn't arm it again.
    if selected && pointer_in_row && !left_row {
        ui.data_mut(|d| {
            d.insert_temp(wheel_slider_key(), id);
            d.remove::<f32>(wheel_id);
        });
        wheel_armed = true;
    } else if wheel_armed && (!enabled || !resp.has_focus() || !pointer_in_row || left_row) {
        ui.data_mut(|d| {
            d.remove::<egui::Id>(wheel_slider_key());
            d.remove::<f32>(wheel_id);
        });
        wheel_armed = false;
    }
    (wheel_armed, pointer_in_row)
}

/// How near the thumb's middle a click counts as on it.
const THUMB_RING: f32 = 7.0;

/// Where a list repeats the same sliders (every submask of a mask has an Edge slider): the row's number.
fn repeated_row_key() -> egui::Id {
    egui::Id::unique("lightcraft-repeated-slider-row")
}

/// The row's number, and the scope of the list, while [`in_repeated_row`] runs.
fn repeated_row(ui: &Ui) -> Option<(usize, egui::Id)> {
    ui.data(|d| d.get_temp(repeated_row_key()))
}

/// Runs `add` as row `row` of a list that repeats the same sliders. A slider's widget id comes from the enclosing
/// scope, so the rows get their own scope (else every row's Edge slider is one widget: they move together and only
/// the last can be grabbed, issue #68). Each slider is named `slider:<id>:<row>` for the control channel, and the
/// first row's also `slider:<id>`. The rows still share the list's label and value column widths.
pub fn in_repeated_row<R>(ui: &mut Ui, row: usize, add: impl FnOnce(&mut Ui) -> R) -> R {
    let outer = repeated_row(ui);
    let scope = outer.map_or_else(|| ui.scope_id(), |(_, scope)| scope);
    ui.data_mut(|d| d.insert_temp(repeated_row_key(), (row, scope)));
    let out = ui.push_id(("repeated-slider-row", row), add).inner;
    ui.data_mut(|d| match outer {
        Some(o) => {
            d.insert_temp(repeated_row_key(), o);
        }
        None => {
            d.remove::<(usize, egui::Id)>(repeated_row_key());
        }
    });
    out
}

/// A develop slider row (name, track, value on one line), keyed by its control's id.
/// Double-click the label or thumb to reset (hovering either says so). Shift-drag = fine adjustment.
/// Scroll sideways over it to nudge it. Click the value to type one: Return or clicking away applies it,
/// Esc keeps the old one. Drag the value sideways to scrub it, as if dragging the thumb (Shift: a tenth
/// as far).
pub fn slider(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>) -> SliderOut {
    slider_named(ui, spec, value, enabled, label_override, None)
}

/// [`slider`] that a screen reader calls `spoken` (already translated) rather than by its short drawn label: the
/// Color Mixer's All view draws "Red" three times, once per group, and says "Red (Hue)", "Red (Saturation)"…
pub fn slider_named(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>, spoken: Option<&str>) -> SliderOut {
    show(ui, &Row { spec, value, enabled, label: label_override, salt: egui::Id::NULL, record: None }, spoken, KelvinScale::default()).0
}

/// The value being typed into the row. One left half typed when the row went away (another photo, the panel closed) is
/// gone with it.
fn kept_draft(ui: &Ui, g: &SliderLayout<'_>) -> Option<Draft> {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|m| {
        let seen = std::mem::replace(m.get_temp_mut_or_default::<u64>(g.typing_id().with("pass")), pass);
        if seen.saturating_add(1) < pass {
            m.remove::<Draft>(g.typing_id());
        }
        m.get_temp(g.typing_id())
    })
}

/// Name the value for the control channel: by its control in the first row of a repeated list, by its row too.
fn register_value(ui: &Ui, spec: &ControlSpec, resp: &Response, rect: Rect, enabled: bool, repeated: Option<usize>) {
    if repeated.is_none_or(|row| row == 0) {
        // (a disabled readout says so: the hover arrow keys leave it alone)
        let hit = super::WidgetHit { id: resp.id, layer_id: resp.layer_id, interact_rect: resp.interact_rect, enabled: enabled && resp.enabled() };
        super::register_hit(ui.ctx(), format!("sliderValue:{}", spec.id), rect, hit);
        // the Crop panel's angle was a field of its own, `cropAngleField`: the value answers to that name too
        if spec.id == CROP_ANGLE {
            super::register_hit(ui.ctx(), "cropAngleField", rect, hit);
        }
    }
    if let Some(row) = repeated {
        register(ui, format!("sliderValue:{}:{row}", spec.id), rect);
    }
}

/// Draws `row` and returns what was done to it, with the track's widget id.
fn show(ui: &mut Ui, row: &Row<'_>, spoken: Option<&str>, kelvin: KelvinScale) -> (SliderOut, egui::Id) {
    let Row { spec, value, label: label_override, salt, .. } = *row;
    let enabled = row.enabled && ui.is_enabled();
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    // the label column fits the longest label among this section's sliders (last frame's widest, or this one's)
    let label_str: String = crate::i18n::tr(label_override.unwrap_or(spec.label)).to_string();
    let label_font = t.font(LABEL_FONT);
    let fixed_label_w = label_column::fixed(ui);
    let label_w = match fixed_label_w {
        // the Edit and Masking panels: one width for the common labels
        Some(w) => w,
        None => {
            let own_w = ui.painter().layout_no_wrap(label_str.clone(), label_font.clone(), Color32::WHITE).size().x;
            shared_column_width(ui, "slider-label-w", own_w)
        }
    };
    // the value column is as wide as the widest text the control can show (its range's ends, digits as the
    // widest one) and shared by the section, so no value moves the track
    let value_font = egui::FontId::new(VALUE_FONT, egui::FontFamily::Proportional);
    let value_w = widest_value_width(ui, spec, &value_font);
    let value_w = shared_column_width(ui, "slider-value-w", value_w);
    // in a fixed column a label too long for it shrinks, then wraps, then takes a line of its own: never cut
    let text_c = if enabled { t.text_label } else { t.text_disabled };
    let fitted = fixed_label_w.map(|_| label_column::place(ui, &label_str, &label_font, label_width(w, label_w), w - 2.0 * SLIDER_PAD, text_c));
    let (row, label_rect, track_rect, value_rect) = label_column::row(ui, fitted.as_ref(), t.slider_row_h, label_w, value_w);
    let id = if salt == egui::Id::NULL { ui.scope_id().with(spec.id) } else { ui.scope_id().with((spec.id, salt)) };
    // a measuring run only takes the row's room: it draws nothing, names nothing and reads no input
    if measuring(ui) {
        return (SliderOut::default(), id);
    }
    let g = SliderLayout { spec, value, enabled, id, track_rect, value_rect, kelvin };
    let resp = ui.interact(track_rect.expand2(vec2(8.0, 2.0)), id, if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let (wheel_armed, pointer_in_row) = update_wheel_arming(ui, id, &resp, row, enabled);
    // screen readers: a slider named after its control, with its value
    let label_text = spoken.map_or_else(|| crate::i18n::tr(label_override.unwrap_or(spec.label)).to_string(), str::to_string);
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, value, label_text.clone()));
    describe_slider(ui, &g, &resp);
    // the name: double-click it to reset, as the thumb (a disabled slider's name is only text)
    let label_resp = ui.interact(label_rect, id.with("label"), if enabled { Sense::click() } else { Sense::hover() });
    // say what the control does (issue #282); the double-click reset itself is unchanged
    let reset_hint = crate::control_help::hover_text(spec, &label_text);
    let label_resp = if enabled { label_resp.on_hover_text(reset_hint.as_str()) } else { label_resp };
    crate::widgets::announce(&label_resp, crate::i18n::tr_format!("Reset {name}", name = label_text.clone()));
    // (in a repeated list the bare names mean the first row)
    let repeated = repeated_row(ui).map(|(row, _)| row);
    let bare = repeated.is_none_or(|row| row == 0);
    if bare {
        register(ui, format!("sliderLabel:{}", spec.id), label_rect);
        let hit = super::WidgetHit { id: resp.id, layer_id: resp.layer_id, interact_rect: resp.interact_rect, enabled: resp.enabled() };
        super::register_hit(ui.ctx(), format!("slider:{}", spec.id), track_rect, hit);
    }
    if let Some(row) = repeated {
        register(ui, format!("slider:{}:{row}", spec.id), track_rect);
    }
    // the value: click it to type an exact one, drag it sideways to scrub (over the label, so it
    // takes the click)
    let value_resp = ui.interact(value_rect, id.with("value"), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    // the name is short ("Exposure value"); how to use it is the description the hover text below gives
    crate::widgets::announce(&value_resp, crate::i18n::tr_format!("{name} value", name = label_text.clone()));
    ui.ctx().accesskit_node_builder(value_resp.id, |node| node.set_role(egui::accesskit::Role::SpinButton));
    register_value(ui, spec, &value_resp, value_rect, enabled, repeated);
    // say that an exact value can be typed here (issue #534: an exact crop angle was hard to find)
    let value_resp = if enabled { value_resp.on_hover_text(crate::i18n::tr(VALUE_HINT)) } else { value_resp };
    // Keep the short focus-acquisition guard, but let an explicit Return/Escape end the edit.
    let mut typing = kept_draft(ui, &g);
    // A scrub: the unrounded track position (0..1) it has reached, so a slow drag adds up instead
    // of rounding back to the same step every frame.
    let mut scrub: Option<f64> = if value_resp.dragged() || value_resp.drag_stopped() { ui.data(|m| m.get_temp(g.scrub_id())) } else { None };
    let scrub_started = begin_scrub(ui, &g, &value_resp, &mut scrub, &mut typing);
    if scrub.is_none() {
        ui.data_mut(|m| m.remove::<f64>(g.scrub_id()));
    }
    update_typing_gesture(ui, &g, &value_resp, &mut typing);
    // right-click: add to or remove from the tab's Favorites (only where a tab opened a scope: `favorites`)
    crate::favorites::row_menu(ui, spec.id, id, [&resp, &label_resp, &value_resp], label_rect.union(track_rect).union(value_rect), enabled);
    let mut out = SliderOut::default();
    // the thumb: a click there doesn't move the value, and resting on it says how to reset (the rest
    // of the track, which is clicked and dragged, gets no tooltip)
    if enabled && !resp.dragged() && resp.hover_pos().is_some_and(|p| g.on_thumb(p)) {
        resp.clone().on_hover_text(reset_hint.as_str());
    }
    if let Some(pos) = scrub {
        scrub_value(ui, &g, &value_resp, pos, scrub_started, &mut out);
    } else if let Some(draft) = typing.take() {
        typing = edit_value(ui, &t, &g, draft, &mut out);
    } else if resp.double_clicked() || label_resp.double_clicked() {
        g.set_whole(&mut out, spec.default);
        out.reset = true;
    } else {
        pointer_edit(ui, &g, &resp, &mut out);
        nudge_edit(ui, &g, &resp, pointer_in_row, &mut out);
        side_scroll_edit(ui, &g, pointer_in_row, &mut out);
        wheel_edit(ui, &g, wheel_armed, pointer_in_row, &mut out);
    }
    cancel_edit(ui, &g, [&resp, &value_resp], &mut out);
    hover_nudge(ui, &g, &value_resp, &mut out);
    let v = out.value.unwrap_or(value);
    // paint
    let hovered = resp.hovered() || resp.dragged();
    // outside the fixed column a label too long for its column shrinks (down to 10 pt) before it is cut
    let mut label_font = label_font;
    while label_font.size > 9.5 && ui.painter().layout_no_wrap(label_str.clone(), label_font.clone(), Color32::WHITE).size().x > label_rect.width() {
        label_font.size = (label_font.size - 0.5).max(9.5);
    }
    let shown_label = fit_text(ui, &label_str, &label_font, label_rect.width());
    // (a fixed column's label is drawn whole)
    let truncated = fixed_label_w.is_none() && shown_label != label_str;
    let p = ui.painter();
    if let Some(label_column::Placed { galley, .. }) = fitted {
        let at = pos2(label_rect.left(), label_rect.center().y - galley.size().y / 2.0);
        p.galley(at, galley, text_c);
    } else {
        p.text(label_rect.right_center(), Align2::RIGHT_CENTER, &shown_label, label_font, text_c);
    }
    if typing.is_none() {
        let value_c = if enabled { t.text } else { t.text_disabled };
        p.text(value_rect.right_center(), Align2::RIGHT_CENTER, readout(spec, v), value_font.clone(), value_c);
        // the scrub pointer, as over Lightroom's values: a drag here changes the value
        if enabled && (value_resp.hovered() || scrub.is_some()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    if truncated && !label_resp.hovered() {
        label_resp.clone().on_hover_text(label_str.as_str());
    }
    let tx = g.to_x(v);
    paint_track(ui, track_rect, spec, &t);
    let thumb_c = match (enabled, hovered) {
        (false, _) => t.text_disabled,
        (true, true) => t.thumb_hover,
        (true, false) => t.thumb,
    };
    paint_thumb(ui.painter(), pos2(tx, track_rect.center().y), thumb_c, enabled);
    // the thumb's spot, for agents and tests (`sliderThumb:<id>`, centred on the value's position)
    // and owned by the slider, so a client can drag it
    if bare {
        let hit = super::WidgetHit { id: resp.id, layer_id: resp.layer_id, interact_rect: resp.interact_rect, enabled: resp.enabled() };
        let thumb = Rect::from_center_size(pos2(tx, track_rect.center().y), vec2(11.0, 14.0));
        super::register_hit(ui.ctx(), format!("sliderThumb:{}", spec.id), thumb, hit);
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    (out, id)
}

/// Escape while the thumb or the value is dragged abandons the drag: the value goes back to where it began.
fn cancel_edit(ui: &mut Ui, g: &SliderLayout, parts: [&Response; 2], out: &mut SliderOut) {
    let key = g.id.with("drag-from");
    if out.drag_started && !out.drag_stopped {
        ui.data_mut(|d| d.insert_temp(key, g.value));
    }
    let Some(before) = ui.data(|d| d.get_temp::<f64>(key)) else { return };
    if super::escape_pressed(ui.ctx()) {
        ui.data_mut(|d| d.remove::<f64>(key));
        ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        // (the button is still down: what is left of the drag moves nothing)
        ui.ctx().stop_dragging();
        take_escape(ui.ctx());
        ui.ctx().stop_dragging();
        ui.data_mut(|d| {
            d.remove::<f64>(key);
            d.remove::<f64>(g.scrub_id());
        });
        *out = SliderOut { value: Some(before), cancelled: true, ..SliderOut::default() };
    } else if out.drag_stopped || !parts.iter().any(|part| part.dragged()) {
        ui.data_mut(|d| d.remove::<f64>(key));
    }
}

/// The arrow keys pressed while the pointer rests on this control's value (`panels::edit::value_keys` queues them),
/// as one whole change; the new value is spoken once the row shows it.
fn hover_nudge(ui: &mut Ui, g: &SliderLayout, value_resp: &Response, out: &mut SliderOut) {
    let announce_key = g.id.with("lc-value-announce");
    if let Some(marker) = ui.data(|data| data.get_temp::<Announce>(announce_key)) {
        let frame = ui.ctx().cumulative_frame_nr();
        if marker.announced.is_some_and(|announced| frame > announced) {
            // The frame that spoke it completed, so it was seen; a discarded pass and its retry share a frame.
            ui.data_mut(|data| data.remove::<Announce>(announce_key));
        } else if g.value != marker.before {
            // Kept until that frame completes: a discarded pass rebuilds the tree in its retry, which needs the flag too.
            ui.ctx().accesskit_node_builder(value_resp.id, |node| node.set_live(egui::accesskit::Live::Polite));
            ui.data_mut(|data| data.insert_temp(announce_key, Announce { announced: Some(frame), ..marker }));
        } else if ui.ctx().cumulative_pass_nr() > marker.pass.saturating_add(2) {
            ui.data_mut(|data| data.remove::<Announce>(announce_key));
        }
    }
    if let Some(steps) = take_value_nudge(ui.ctx(), g.spec.id)
        && g.enabled
        && out.value.is_none()
    {
        let after = nudged(g.spec, g.value, f64::from(steps));
        if g.differs(after) {
            g.set_whole(out, after);
            let marker = Announce { before: g.value, pass: ui.ctx().cumulative_pass_nr(), announced: None };
            ui.data_mut(|data| data.insert_temp(announce_key, marker));
        }
    }
}

/// A value being typed into a slider: the text, the frames it has been open, and whether the press that opened it is
/// still down.
type Draft = (String, u8, bool);

/// What a slider is, as its interaction code needs it.
struct SliderLayout<'a> {
    spec: &'a ControlSpec,
    value: f64,
    enabled: bool,
    id: egui::Id,
    /// where the thumb moves
    track_rect: Rect,
    /// the readout, where a value is typed or scrubbed
    value_rect: Rect,
    /// the scale of the Kelvin temperature's track
    kelvin: KelvinScale,
}

impl SliderLayout<'_> {
    fn typing_id(&self) -> egui::Id {
        self.id.with("typing")
    }

    fn scrub_id(&self) -> egui::Id {
        self.id.with("scrub-pos")
    }

    /// The text field a value is typed in.
    fn field_id(&self) -> egui::Id {
        crate::text_field::id(&format!("sliderField:{}", self.spec.id))
    }

    fn step(&self) -> f64 {
        self.spec.step.max(1e-9)
    }

    /// `v` on the control's steps and within its range.
    fn snap(&self, v: f64) -> f64 {
        ((v / self.step()).round() * self.step()).clamp(self.spec.min, self.spec.max)
    }

    /// Whether `nv` is a different value from the one shown.
    fn differs(&self, nv: f64) -> bool {
        (nv - self.value).abs() > 1e-12
    }

    /// value ↔ track position: linear, except for the Kelvin temperature (`ControlSpec::position_on`)
    fn position(&self, v: f64) -> f64 {
        self.spec.position_on(v, self.kelvin)
    }

    fn value_at(&self, position: f64) -> f64 {
        self.spec.value_at_on(position, self.kelvin)
    }

    fn to_x(&self, v: f64) -> f32 {
        self.track_rect.left() + self.position(v) as f32 * self.track_rect.width()
    }

    /// How far along the track a scrub of the value moves per point: as far as the same drag on the thumb, except for the
    /// crop angle, which is set to a hundredth of a degree.
    fn scrub_rate(&self) -> f64 {
        if self.spec.id == CROP_ANGLE { ANGLE_SCRUB / (self.spec.max - self.spec.min) } else { 1.0 / f64::from(self.track_rect.width()) }
    }

    fn value_at_x(&self, x: f32) -> f64 {
        self.value_at(f64::from((x - self.track_rect.left()) / self.track_rect.width()))
    }

    /// Whether `p` is on the thumb.
    fn on_thumb(&self, p: egui::Pos2) -> bool {
        (p.x - self.to_x(self.value)).abs() <= THUMB_RING + 1.0
    }

    /// A change made in one go (a click, a key, a wheel step): it starts and stops the drag at once.
    fn set_whole(&self, out: &mut SliderOut, nv: f64) {
        out.value = Some(nv);
        out.drag_started = true;
        out.drag_stopped = true;
    }

    /// Move to `nv` as a whole change, when it is a different value.
    fn set_whole_if_changed(&self, out: &mut SliderOut, nv: f64) {
        if self.differs(nv) {
            self.set_whole(out, nv);
        }
    }
}

/// Tell screen readers the slider's range, step and the value as shown ("+0.50", "5600").
fn describe_slider(ui: &Ui, g: &SliderLayout, resp: &Response) {
    let shown = readout(g.spec, g.value);
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_min_numeric_value(g.spec.min);
        node.set_max_numeric_value(g.spec.max);
        node.set_numeric_value_step(g.spec.step);
        node.set_value(shown);
        if g.enabled {
            node.add_action(egui::accesskit::Action::Increment);
            node.add_action(egui::accesskit::Action::Decrement);
        }
    });
}

/// A press on the readout that moves sideways starts a scrub: the edit the press opened is dropped. Returns whether
/// a scrub started this frame (`scrub` then holds its first position).
fn begin_scrub(ui: &mut Ui, g: &SliderLayout, value_resp: &Response, scrub: &mut Option<f64>, typing: &mut Option<Draft>) -> bool {
    if !g.enabled || scrub.is_some() || !value_resp.dragged() {
        return false;
    }
    let (Some(origin), Some(p)) = ui.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos())) else { return false };
    if (p.x - origin.x).abs() < SCRUB_START {
        return false;
    }
    *typing = None;
    ui.data_mut(|m| m.remove::<Draft>(g.typing_id()));
    ui.memory_mut(|m| m.surrender_focus(g.field_id()));
    // the travel so far counts, so the value doesn't lag the pointer by the start distance
    let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
    *scrub = Some((g.position(g.value) + f64::from(p.x - origin.x) * g.scrub_rate() * fine).clamp(0.0, 1.0));
    true
}

/// Open the typed edit on a press or click of the readout; drop it when the press ends elsewhere.
fn update_typing_gesture(ui: &mut Ui, g: &SliderLayout, value_resp: &Response, typing: &mut Option<Draft>) {
    let value_pressed = value_resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
    // Focus on the owned primary press before fast typing; retain the readout's click activation.
    if g.enabled && typing.is_none() && (value_resp.clicked() || value_pressed) {
        *typing = Some((shown_value(g.spec, g.value).trim_start_matches('+').to_string(), 0, value_pressed));
    }
    let value_released = ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
    // A release over the value keeps the field the press opened, however long the button was held
    // (a press held past egui's click time ends without a click). A release elsewhere cancels the
    // gesture, and a press that scrubs already dropped the field above.
    let released_over_value = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| g.value_rect.contains(p));
    if value_released && !released_over_value && typing.as_ref().is_some_and(|(_, _, pressed)| *pressed) && !value_resp.clicked() {
        *typing = None;
        ui.data_mut(|m| m.remove::<Draft>(g.typing_id()));
        ui.memory_mut(|m| m.surrender_focus(g.field_id()));
    }
}

/// Scrubbing the value moves it as dragging the thumb would: the pointer's sideways travel over the track's width (a
/// tenth with Shift), on the control's steps. `pos` is the unrounded track position reached so far.
fn scrub_value(ui: &mut Ui, g: &SliderLayout, value_resp: &Response, mut pos: f64, started: bool, out: &mut SliderOut) {
    if !started && value_resp.dragged() {
        let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
        let dx = ui.input(|i| i.pointer.delta().x);
        pos = (pos + f64::from(dx) * g.scrub_rate() * fine).clamp(0.0, 1.0);
    }
    let nv = g.snap(g.value_at(pos));
    if g.differs(nv) {
        out.value = Some(nv);
    }
    out.drag_started = started;
    if value_resp.drag_stopped() {
        out.drag_stopped = true;
        ui.data_mut(|m| m.remove::<f64>(g.scrub_id()));
    } else {
        ui.data_mut(|m| m.insert_temp(g.scrub_id(), pos));
    }
}

/// The text field over the readout while a value is typed. Returns the draft to keep, if the edit goes on.
fn edit_value(ui: &mut Ui, t: &Tokens, g: &SliderLayout, draft: Draft, out: &mut SliderOut) -> Option<Draft> {
    let (mut text, frames, pressed) = draft;
    // Keep the owned opening release focused without restarting its draft or selection.
    // egui gives that release's click to the readout, so the field under it gives up the focus
    // whatever frame it lands on (issue #1362): the field takes it back after drawing too.
    let released = ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
    let opening_release = pressed && released;
    if opening_release {
        ui.memory_mut(|m| m.request_focus(g.field_id()));
    }
    let pressed = pressed && !released;
    // a child over the value, so the field never moves the rows around it
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(g.value_rect).layout(egui::Layout::right_to_left(egui::Align::Center)));
    // the old value is selected when the field takes the focus, so typing replaces it
    let field = crate::text_field::TextField::singleline(&format!("sliderField:{}", g.spec.id), &mut text)
        .font(t.font(12.5))
        .horizontal_align(egui::Align::RIGHT)
        .width(g.value_rect.width())
        .margin(egui::Margin::ZERO)
        .select_on_focus(true)
        .begin_edit(frames == 0)
        .show(&mut child);
    if (frames < 2 || opening_release) && !matches!(field.ending, Some(crate::text_field::Ending::Return | crate::text_field::Ending::Escape)) {
        field.response.request_focus();
        let draft = (text, frames.saturating_add(1), pressed);
        ui.data_mut(|m| m.insert_temp(g.typing_id(), draft.clone()));
        return Some(draft);
    }
    if field.ending.is_some() || !field.editing || !g.enabled {
        // Esc (or the slider turning off) keeps the old value; Return or clicking away applies
        let cancelled = !g.enabled || field.cancelled();
        if field.cancelled() {
            take_escape(ui.ctx());
        }
        // (an angle may carry its degree sign)
        let text = if g.spec.id == CROP_ANGLE { text.trim().trim_end_matches('°') } else { text.as_str() };
        if let Some(nv) = typed_value(g.spec, text).filter(|nv| !cancelled && g.differs(*nv)) {
            g.set_whole(out, nv);
        }
        ui.data_mut(|m| m.remove::<Draft>(g.typing_id()));
        return None;
    }
    let draft = (text, frames, pressed);
    ui.data_mut(|m| m.insert_temp(g.typing_id(), draft.clone()));
    Some(draft)
}

/// Dragging the thumb or the track, or clicking the track.
fn pointer_edit(ui: &mut Ui, g: &SliderLayout, resp: &Response, out: &mut SliderOut) {
    if resp.drag_started() {
        out.drag_started = true;
    }
    if (resp.dragged() || resp.drag_started())
        && let Some(p) = resp.interact_pointer_pos()
    {
        let raw = if ui.input(|i| i.modifiers.shift) { fine_drag_value(ui, g) } else { g.value_at_x(p.x) };
        let nv = g.snap(raw);
        if g.differs(nv) {
            out.value = Some(nv);
        }
    } else if resp.clicked()
        && let Some(p) = resp.interact_pointer_pos()
        // a click on the thumb leaves it there, so the first click of a double-click on it isn't a
        // history step of its own before the reset
        && !g.on_thumb(p)
    {
        g.set_whole(out, g.snap(g.value_at_x(p.x)));
    }
    if resp.drag_stopped() {
        out.drag_stopped = true;
    }
}

/// A tenth of the pointer's movement along the track; the unrounded position is kept, so a slow drag adds up instead
/// of rounding back to the same step every frame.
fn fine_drag_value(ui: &mut Ui, g: &SliderLayout) -> f64 {
    let step = g.step();
    let fine_id = g.id.with("fine-pos");
    let dx = ui.input(|i| i.pointer.delta().x);
    let kept = ui.data(|m| m.get_temp::<f64>(fine_id)).filter(|&p| ((g.value_at(p) / step).round() * step - g.value).abs() < step / 2.0);
    let pos = (kept.unwrap_or_else(|| g.position(g.value)) + f64::from(dx / g.track_rect.width()) * 0.1).clamp(0.0, 1.0);
    ui.data_mut(|m| m.insert_temp(fine_id, pos));
    g.value_at(pos)
}

/// The arrow keys (with either a hovered or a focused slider; Shift: five steps) and a screen reader's actions.
fn nudge_edit(ui: &mut Ui, g: &SliderLayout, resp: &Response, pointer_in_row: bool, out: &mut SliderOut) {
    let (inc, dec) = accessibility_nudge(ui, resp);
    if !g.enabled || out.value.is_some() || !(pointer_in_row || resp.has_focus() || inc || dec) {
        return;
    }
    // a key during a drag (of this slider or another) must not end it as an edit of its own
    if ui.input(|i| i.pointer.any_down()) && ui.ctx().dragged_id().is_some() {
        return;
    }
    let focused = resp.has_focus();
    if focused {
        // the arrows are the slider's, not egui's way to the next control
        let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
    }
    let (up, down, shift) = ui.input_mut(|i| {
        let shift = i.modifiers.shift;
        let m = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        // (Left and Right too for the slider with the keyboard; under the pointer alone they go to the next photo)
        let up = i.consume_key(m, egui::Key::ArrowUp) || focused && i.consume_key(m, egui::Key::ArrowRight);
        let down = i.consume_key(m, egui::Key::ArrowDown) || focused && i.consume_key(m, egui::Key::ArrowLeft);
        (up, down, shift)
    });
    let (up, down) = (up || inc, down || dec);
    if up || down {
        let nv = nudged(g.spec, g.value, if up { 1.0 } else { -1.0 } * if shift { 5.0 } else { 1.0 });
        g.set_whole_if_changed(out, nv);
    }
}

/// Sideways scrolling (a trackpad swipe, a tilting wheel, Shift+wheel) adjusts the slider under
/// the pointer, selected or not: the panel only scrolls vertically, so nothing else wants it.
/// Only a mostly sideways movement counts, so a slightly diagonal swipe that scrolls the panel
/// leaves the sliders it passes alone. Right raises the value, as dragging the thumb right does.
fn side_scroll_edit(ui: &mut Ui, g: &SliderLayout, pointer_in_row: bool, out: &mut SliderOut) {
    let side_id = g.id.with("side-rem");
    let (dx, dy) = ui.input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y));
    if !g.enabled || out.value.is_some() || !pointer_in_row || dx.abs() <= dy.abs() {
        ui.data_mut(|m| m.remove::<f32>(side_id));
        return;
    }
    // the vertical part would scroll the panel and move the slider out from under the pointer
    ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    let mut remainder = ui.data(|m| m.get_temp::<f32>(side_id)).unwrap_or(0.0);
    let steps = wheel_nudges(&mut remainder, dx);
    ui.data_mut(|m| m.insert_temp(side_id, remainder));
    if steps != 0.0 {
        g.set_whole_if_changed(out, nudged(g.spec, g.value, steps));
    }
}

/// Wheel nudges require an explicitly selected (armed) slider, unlike regular panel scrolling.
/// Consume only the vertical component so a trackpad's horizontal scroll still works.
fn wheel_edit(ui: &mut Ui, g: &SliderLayout, armed: bool, pointer_in_row: bool, out: &mut SliderOut) {
    if !armed || !g.enabled || out.value.is_some() || !pointer_in_row {
        return;
    }
    let delta = ui.input_mut(|i| {
        let dy = i.smooth_scroll_delta.y;
        if dy != 0.0 {
            i.smooth_scroll_delta.y = 0.0;
        }
        dy
    });
    if delta == 0.0 {
        return;
    }
    let wheel_id = g.id.with("wheel-rem");
    let mut remainder = ui.data(|m| m.get_temp::<f32>(wheel_id)).unwrap_or(0.0);
    let steps = wheel_nudges(&mut remainder, delta);
    ui.data_mut(|m| m.insert_temp(wheel_id, remainder));
    if steps != 0.0 {
        g.set_whole_if_changed(out, nudged(g.spec, g.value, steps));
    }
}
