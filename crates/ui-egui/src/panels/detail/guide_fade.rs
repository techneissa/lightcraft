//! Fork (issue #526): opacity of on-photo Radial and Linear gradient guides. They show while the pointer is over
//! the photo, while a guide is dragged, or while one of its handles has keyboard focus, and fade out over
//! [`FADE`] once none of those holds.

/// How long a gradient guide takes to fade out once the pointer leaves the photo (seconds).
pub(in crate::panels::detail) const FADE: f64 = 0.15;

/// How opaque a guide is: 1 while `live`, then fading linearly to 0 over [`FADE`] seconds from the last moment
/// it was (`since`: seconds since then, `None` if never live).
pub(in crate::panels::detail) fn opacity(live: bool, since: Option<f64>) -> f32 {
    if live {
        return 1.0;
    }
    match since {
        Some(s) if s < FADE => (1.0 - s.max(0.0) / FADE) as f32,
        _ => 0.0,
    }
}

/// Opacity for the guide identified by `id` now. When `suppressed` (an ⌥-drag preview or slider adjustment),
/// hides immediately without refreshing the fade timer; otherwise stays at 1 while `live` and fades to 0 over
/// [`FADE`] seconds, requesting repaints while fading.
pub(in crate::panels::detail) fn now(ui: &egui::Ui, id: egui::Id, live: bool, suppressed: bool) -> f32 {
    if suppressed {
        ui.ctx().data_mut(|m| m.remove::<f64>(id));
        return 0.0;
    }
    let time = ui.input(|i| i.time);
    if live {
        ui.ctx().data_mut(|m| m.insert_temp(id, time));
    }
    let since = ui.ctx().data(|m| m.get_temp::<f64>(id)).map(|t| time - t);
    let alpha = opacity(live, since);
    if alpha > 0.0 && alpha < 1.0 {
        ui.ctx().request_repaint();
    }
    alpha
}

/// Clear the stored fade timestamp for `id` (when the guide stops being active, so reopening it off-photo
/// doesn't replay an old fade).
pub(in crate::panels::detail) fn reset(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|m| m.remove::<f64>(id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_opacity_shows_when_live_and_fades_out_when_away() {
        assert_eq!(opacity(false, None), 0.0);
        assert_eq!(opacity(true, None), 1.0);
        let early = opacity(false, Some(FADE * 0.25));
        let late = opacity(false, Some(FADE * 0.75));
        assert!(early < 1.0 && late < early && late > 0.0);
        assert_eq!(opacity(false, Some(FADE)), 0.0);
    }
}
