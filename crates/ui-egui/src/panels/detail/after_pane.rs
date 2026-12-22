//! Fork (issue #552): the tools drawn on the photo stay on the pane that shows the edited photo. Side by side (or
//! stacked), the loupe's one response also covers the Before pane, where a tool's map of the After photo means nothing.

use egui::response::Flags;
use egui::{Pos2, Rect, Response};

/// `resp` as a tool on `pane` sees it: unchanged while the pointer belongs to the pane, else without any pointer.
/// A drag belongs to the pane its press was on, so one begun on the pane goes on past its edge, and one begun
/// outside never becomes the tool's. Asking twice in a frame gives the same answer.
pub(in crate::panels::detail) fn response(resp: &Response, pane: Rect) -> Response {
    // (egui forgets where a press was when it is released, the frame the drag or click ends)
    let key = egui::Id::unique("lc-after-pane-press");
    let (origin, released) = resp.ctx.input(|i| (i.pointer.press_origin(), i.pointer.any_released()));
    let press: Option<Pos2> = resp.ctx.data_mut(|d| match origin {
        Some(q) => {
            d.insert_temp(key, q);
            Some(q)
        }
        None if released => d.get_temp(key),
        None => {
            d.remove::<Pos2>(key);
            None
        }
    });
    let mut own = resp.clone();
    if press.or(resp.interact_pointer_pos()).or(resp.hover_pos()).is_some_and(|q| !pane.contains(q)) {
        own.flags &= Flags::ENABLED | Flags::VISIBLE;
        own.interact_pointer_pos_or_nan = Pos2::NAN;
    }
    own
}
