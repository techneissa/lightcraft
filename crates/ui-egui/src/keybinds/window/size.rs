//! The Keyboard Shortcuts window's size: it opens at about 1000 × 640, can be dragged larger or
//! smaller, and opens at the size it was left at (saved in the settings, `shortcutsWindowSize`).
//! The list takes the height the window gives it.

use egui::{Vec2, vec2};

use crate::LightcraftApp;

/// The size it opens at the first time.
pub const DEFAULT: Vec2 = vec2(1000.0, 640.0);
/// The window's frame around its content (margins and stroke), the scroll bar's room and the list's
/// columns at their narrowest: what the smallest width must hold so the When column and its + show.
const CHROME_W: f32 = 40.0;
/// The smallest it is dragged to: the columns still fit.
pub const MIN: Vec2 = vec2(super::rows::MIN_LIST_W + super::SCROLL_BAR + CHROME_W, 420.0);
/// What a very small screen still gets: the title, the search, a few rows and the buttons.
const SMALLEST: Vec2 = vec2(400.0, 280.0);
/// Room left around the window on the screen.
const MARGIN: f32 = 12.0;
/// The least height the list is given, so a short window still shows a few rows.
const MIN_LIST: f32 = 48.0;
/// Room below the list before it has been measured (the status line and the footer).
const BELOW_GUESS: f32 = 64.0;
const BODY_BOTTOM: &str = "shortcuts-body-bottom";
const CONTENT_BOTTOM: &str = "shortcuts-content-bottom";
const LIST_BOTTOM: &str = "shortcuts-list-bottom";

/// The largest the window is dragged to on a screen of `screen` points.
pub fn max_size(screen: Vec2) -> Vec2 {
    vec2((screen.x - MARGIN).max(SMALLEST.x), (screen.y - MARGIN).max(SMALLEST.y))
}

/// The smallest it is dragged to on a screen that holds [`MIN`]: never beyond what `screen` holds.
pub fn min_size(screen: Vec2) -> Vec2 {
    MIN.min(max_size(screen))
}

/// The size to open at: the remembered one, else [`DEFAULT`], never beyond what the screen holds.
pub fn opening_size(app: &LightcraftApp, screen: Vec2) -> Vec2 {
    let saved = app.ui.settings.shortcuts_window_size.map(|[w, h]| vec2(w, h)).filter(|s| s.x.is_finite() && s.y.is_finite());
    let want = saved.unwrap_or(DEFAULT);
    let max = max_size(screen);
    let min = min_size(screen);
    vec2(want.x.clamp(min.x, max.x), want.y.clamp(min.y, max.y))
}

/// Remember the window's `size` once the user is done dragging. A size that is what it opened at
/// (the remembered one, or the default, squeezed onto a small screen) is not a choice and is not
/// saved, so a large size kept for a large screen survives a visit to a small one; any other size
/// is, even one at the screen's limit. Returns whether it was saved.
pub fn remember(app: &mut LightcraftApp, size: Vec2, screen: Vec2) -> bool {
    if !(size.x.is_finite() && size.y.is_finite()) || (size - opening_size(app, screen)).length() < 1.0 {
        return false;
    }
    app.ui.settings.shortcuts_window_size = Some([size.x.round(), size.y.round()]);
    true
}

/// Where the dialog's content ends this frame (after the footer under the list), for [`list_height`] on the next.
pub fn note_content_bottom(ui: &egui::Ui) {
    if !crate::widgets::measuring(ui) {
        let y = ui.min_rect().bottom();
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(CONTENT_BOTTOM), y));
    }
}

/// The window's body has `room` points of height from here down; [`list_height`] shares them out.
pub fn note_body_room(ui: &egui::Ui, room: f32) {
    let bottom = ui.cursor().top() + room;
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(BODY_BOTTOM), bottom));
}

/// Where the list ended this frame.
pub(super) fn note_list_bottom(ui: &egui::Ui, y: f32) {
    if !crate::widgets::measuring(ui) {
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(LIST_BOTTOM), y));
    }
}

/// The height of the list: what the window offers less what sits below it, in whole points so the
/// window never grows by a fraction each frame.
pub(super) fn list_height(ui: &egui::Ui) -> f32 {
    let (content, list) = ui.ctx().data(|d| (d.get_temp::<f32>(egui::Id::unique(CONTENT_BOTTOM)), d.get_temp::<f32>(egui::Id::unique(LIST_BOTTOM))));
    let below = match (content, list) {
        (Some(c), Some(l)) if c >= l && c - l < 400.0 => c - l,
        _ => BELOW_GUESS,
    };
    let bottom = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::unique(BODY_BOTTOM)));
    let room = bottom.map_or(ui.available_height(), |bottom| bottom - ui.cursor().top());
    let h = (room - below).floor();
    if h.is_finite() { h.max(MIN_LIST) } else { 300.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> LightcraftApp {
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default())
    }

    #[test]
    fn it_opens_at_1000_by_640_until_a_size_is_remembered() {
        let mut a = app();
        let screen = vec2(1800.0, 1100.0);
        assert_eq!(opening_size(&a, screen), vec2(1000.0, 640.0));
        assert!(remember(&mut a, vec2(1200.0, 800.0), screen));
        assert_eq!(opening_size(&a, screen), vec2(1200.0, 800.0));
        assert!(!remember(&mut a, vec2(1200.0, 800.0), screen), "an unchanged size is not saved again");
    }

    #[test]
    fn a_small_screen_squeezes_it_without_losing_the_choice() {
        let mut a = app();
        let big = vec2(1800.0, 1100.0);
        assert!(remember(&mut a, vec2(1400.0, 900.0), big));
        let small = vec2(1100.0, 700.0);
        assert_eq!(opening_size(&a, small), max_size(small));
        assert!(!remember(&mut a, max_size(small), small), "what it opened at is not a choice");
        assert_eq!(a.ui.settings.shortcuts_window_size, Some([1400.0, 900.0]));
        // dragging it smaller there is
        assert!(remember(&mut a, vec2(900.0, 600.0), small));
        assert_eq!(a.ui.settings.shortcuts_window_size, Some([900.0, 600.0]));
    }

    #[test]
    fn a_size_dragged_to_the_screens_limit_is_saved() {
        let mut a = app();
        let screen = vec2(1800.0, 1100.0);
        assert_eq!(opening_size(&a, screen), DEFAULT);
        assert!(remember(&mut a, max_size(screen), screen), "the user chose the whole screen");
        assert_eq!(a.ui.settings.shortcuts_window_size, Some([max_size(screen).x, max_size(screen).y]));
        assert_eq!(opening_size(&a, screen), max_size(screen));
    }

    #[test]
    fn the_smallest_width_holds_the_columns() {
        let list = MIN.x - super::super::SCROLL_BAR - CHROME_W;
        assert!(list >= super::super::rows::MIN_LIST_W, "{list}");
        const { assert!(MIN.x < 760.0) };
    }

    #[test]
    fn a_damaged_saved_size_falls_back() {
        let mut a = app();
        a.ui.settings.shortcuts_window_size = Some([f32::NAN, 10.0]);
        assert_eq!(opening_size(&a, vec2(1800.0, 1100.0)), DEFAULT);
        a.ui.settings.shortcuts_window_size = Some([10.0, 10.0]);
        assert_eq!(opening_size(&a, vec2(1800.0, 1100.0)), MIN);
    }
}
