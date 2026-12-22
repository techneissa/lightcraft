//! The grading wheel the fork's panels share (`fork/merging.md`).

use super::super::{Color32, Pos2, Rect, Stroke, pos2, vec2};
use super::{
    Align2, Tokens, TypeRole, WHEEL_CAPTURE, WheelCapture, WheelGrab, WheelLock, WheelMods, eye_measuring, give_pointer_back, paint_wheel,
    wheel_pick, wheel_pointer,
};

/// Inputs to [`interactive_wheel`], shared by global Color Grading and mask Color Grading.
pub(crate) struct WheelCfg<'a> {
    pub widget_id: &'a str,
    pub id_salt: &'a str,
    pub label: &'a str,
    pub announce_name: String,
    pub wheel: lightcraft_develop::Wheel,
    pub center: Pos2,
    pub rad: f32,
    pub readout: bool,
    pub hidden: bool,
    /// The wheel takes the pointer (`false` while a control over it holds the press).
    pub input: bool,
}

/// Interaction output from [`interactive_wheel`].
pub(crate) struct WheelOut {
    pub drag_started: bool,
    pub drag_stopped: bool,
    pub clicked: bool,
    pub double_clicked: bool,
    pub value: Option<(f64, f64)>,
    pub key_reset: bool,
    pub hovering: bool,
}

/// Keyboard adjustment for a focused colour wheel: Left/Right adjust hue, Up/Down adjust saturation,
/// Delete/Backspace reset both to 0.
fn wheel_key_edit(ui: &egui::Ui, wh: lightcraft_develop::Wheel) -> (Option<(f64, f64)>, bool) {
    let (step, left, right, up, down, reset) = ui.input(|i| {
        let step = if i.modifiers.alt {
            1.0
        } else if i.modifiers.shift {
            15.0
        } else {
            5.0
        };
        (
            step,
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
        )
    });
    if reset {
        return (None, true);
    }
    let dh = if right {
        step
    } else if left {
        -step
    } else {
        0.0
    };
    let ds = if up {
        step
    } else if down {
        -step
    } else {
        0.0
    };
    if dh == 0.0 && ds == 0.0 {
        return (None, false);
    }
    let hue = (wh.hue + dh).rem_euclid(360.0).round();
    let sat = (wh.sat + ds).clamp(0.0, 100.0).round();
    (Some((hue, sat)), false)
}

/// One interactive colour grading wheel: drag/click to pick hue and saturation (Shift locks hue,
/// Cmd/Ctrl locks saturation, Alt fine-adjusts), keyboard arrows when focused, double-click to reset.
pub(crate) fn interactive_wheel(ui: &mut egui::Ui, cfg: &WheelCfg<'_>) -> WheelOut {
    let t = Tokens::get(ui.ctx());
    let (c, rad, wh) = (cfg.center, cfg.rad, cfg.wheel);
    let r = Rect::from_center_size(c, vec2(rad * 2.0, rad * 2.0));
    let hovering = ui.rect_contains_pointer(r.expand(10.0));
    let wheel_input = cfg.input && !eye_measuring(ui) && ui.is_enabled();
    // The panel paints the wheel; the framework senses it (press, drag, double-click, its node and tooltip). A
    // measuring run senses nothing.
    let target = crate::panels::detail::host::live(ui).then(|| {
        crate::panels::detail::host::target(
            ui,
            ("wheel", cfg.id_salt),
            r,
            crate::panels::detail::host::Target::new(cfg.announce_name.clone())
                .tooltip(crate::i18n::tr(
                    "Drag to set hue and saturation. Hold Shift to keep the hue, Cmd/Ctrl to keep the saturation, Alt/Option to fine-adjust. Double-click to reset.",
                ))
                .drag(),
        )
    });
    let resp = target.as_ref().map_or_else(|| ui.response(), |target| target.response.clone());
    let double_clicked = target.as_ref().is_some_and(crate::panels::detail::host::HostOutput::double_clicked);
    // the release of a drag (the framework's response reports no drag_stopped on that pass)
    let drag_ended = resp.drag_stopped() || target.as_ref().is_some_and(crate::panels::detail::host::HostOutput::drag_ended);
    if let Some(target) = &target {
        crate::widgets::register_response(cfg.widget_id, r, &target.response);
    }
    paint_wheel(ui.painter(), c, rad);
    if cfg.hidden {
        ui.painter().circle_filled(c, rad, Color32::from_black_alpha(150));
    }
    // the large single wheel: dashed rings at 25 / 50 / 75 % saturation to judge strength by eye
    if !cfg.readout {
        for f in [0.25f32, 0.5, 0.75] {
            let ring_rad = rad * f;
            let n = (ring_rad * std::f32::consts::TAU / 2.0).max(8.0) as usize;
            let ring: Vec<Pos2> = (0..=n).map(|k| c + egui::Vec2::angled(k as f32 / n as f32 * std::f32::consts::TAU) * ring_rad).collect();
            ui.painter().extend(egui::Shape::dashed_line(&ring, Stroke::new(0.8, Color32::from_white_alpha(45)), 4.0, 3.5));
        }
    }
    let a = (wh.hue as f32).to_radians();
    let dot = c + vec2(a.cos(), -a.sin()) * rad * (wh.sat as f32 / 100.0);
    // Modifiers (as in Lightroom): Shift keeps the hue, Cmd/Ctrl keeps the saturation, Alt moves
    // the puck a tenth as far as the pointer. Pressing or releasing one mid-drag re-grabs the
    // puck as it is at that moment.
    let grab_id = egui::Id::unique(("wheelGrab", cfg.id_salt));
    let mods = ui.input(|i| WheelMods::from_modifiers(i.modifiers));
    let pointer = if wheel_input { wheel_pointer(ui, &resp) } else { None };
    let grab = match pointer {
        Some(q) if resp.dragged() || resp.clicked() => {
            let held = ui.data(|m| m.get_temp::<WheelGrab>(grab_id)).filter(|g| g.mods == mods && !resp.drag_started());
            Some(held.unwrap_or_else(|| {
                let origin = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).unwrap_or(q) } else { q };
                let g = WheelGrab::new(mods, wh.hue as f32, wh.sat as f32, origin - c, rad);
                ui.data_mut(|m| m.insert_temp(grab_id, g));
                g
            }))
        }
        _ => {
            // (a measuring run of the wheel senses nothing: it leaves the grab of a drag under way alone)
            if target.is_some() {
                ui.data_mut(|m| m.remove::<WheelGrab>(grab_id));
            }
            None
        }
    };
    let guide = Stroke::new(1.5, Color32::from_white_alpha(170));
    match grab.and_then(|g| g.lock()) {
        Some(WheelLock::Hue(h)) => {
            let a = h.to_radians();
            ui.painter().line_segment([c, c + vec2(a.cos(), -a.sin()) * rad], guide);
        }
        Some(WheelLock::Sat(s)) => {
            ui.painter().circle_stroke(c, rad * s / 100.0, guide);
        }
        None => {}
    }
    // the neutral centre (issue #559), under the point
    ui.painter().circle_filled(c, 2.0, Color32::WHITE);
    ui.painter().circle_filled(dot, 5.0, if cfg.hidden { Color32::from_gray(150) } else { Color32::WHITE });
    ui.painter().circle_stroke(dot, 5.0, Stroke::new(1.0, Color32::BLACK));
    ui.painter().text(
        pos2(c.x, c.y + rad + 12.0),
        Align2::CENTER_CENTER,
        crate::i18n::tr(cfg.label),
        Tokens::role(ui, TypeRole::Label),
        t.text_label,
    );

    let mut value = if wheel_input
        && (resp.dragged() || resp.clicked())
        && let Some(q) = pointer
    {
        let (hue, sat) = grab.map_or_else(|| wheel_pick(q - c, rad, None), |g| g.pick(q - c, rad));
        Some((f64::from(hue.round()), f64::from(sat.round())))
    } else {
        None
    };
    let mut key_reset = false;
    if wheel_input && resp.has_focus() && value.is_none() {
        let (kv, kr) = wheel_key_edit(ui, wh);
        value = kv;
        key_reset = kr;
    }
    // released, or Esc (egui ends a drag on it)
    if drag_ended
        && let Some(held) = ui.ctx().data_mut(|m| m.remove_temp::<WheelCapture>(egui::Id::unique(WHEEL_CAPTURE)))
        && !held.dropped
    {
        give_pointer_back(ui.ctx(), held.origin);
    }
    // hue and saturation readout: centred above the wheel, shown like the eye (no fade)
    if cfg.readout && (hovering || resp.dragged() || resp.has_focus()) {
        ui.painter().text(
            pos2(c.x, r.top() - 13.0),
            Align2::CENTER_CENTER,
            format!("H {}°  S {}", wh.hue.round() as i64, wh.sat.round() as i64),
            Tokens::role(ui, TypeRole::Caption),
            t.text_label,
        );
    }
    WheelOut {
        drag_started: wheel_input && resp.drag_started(),
        drag_stopped: wheel_input && drag_ended,
        clicked: wheel_input && resp.clicked(),
        double_clicked: wheel_input && double_clicked,
        value,
        key_reset,
        hovering,
    }
}
