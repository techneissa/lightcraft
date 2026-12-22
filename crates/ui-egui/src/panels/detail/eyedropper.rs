//! The eyedropper magnifier on the photo (issue #459): every on-canvas eyedropper (white balance, Color Range, Point
//! Color, Recolor's two) shows [`crate::widgets::magnifier`] while the pointer is over the photo. It reads the pixels
//! drawn on screen at the pointer: the zoom window's where one is up (at 100 % and above, one cell is one photo pixel),
//! else the whole-frame render's.

use egui::{Pos2, Rect, Response, vec2};
use lightcraft_catalog::PhotoId;

use super::super::fit_texture_rect;
use super::super::window::DrawnWindow;
use crate::LightcraftApp;
use crate::render::Slot;
use crate::widgets::magnifier::{self, Patch};

/// The magnifier's reading this frame: the patch of pixels and where the pointer is.
pub struct Magnified {
    pub patch: Patch,
    pub at: Pos2,
    /// The long edge (pixels) of the whole frame the patch's pixels are of.
    pub long: usize,
}

/// Ask the pick command with parameters `p` for the pixel the magnifier outlines: at the size of the render it was read
/// from. The command reads it where its own tool works, so a curve, vignette or grain after the tool is in the
/// magnifier but not in the colour kept (#555). Without a magnifier the command reads a small area.
pub(in crate::panels::detail) fn read_at(app: &LightcraftApp, p: &mut serde_json::Value) {
    if let Some(m) = &app.eyedropper {
        p["edge"] = serde_json::json!(m.long);
    }
}

/// An on-canvas tool that picks a colour or a neutral from the photo.
pub(crate) fn armed(tool: &str) -> bool {
    matches!(tool, "wbPicker" | "colorRange" | "pointColor")
        || crate::panels::edit::keep_color_pick_target(tool).is_some()
        || crate::panels::mask_recolor::pick_target(tool).is_some()
        || crate::panels::edit::color_swap_pick_target(tool).is_some()
}

/// Read the pixels under the pointer into `app.eyedropper` (cleared when no eyedropper is armed or the pointer is not on
/// the photo). `views` are the photo's views, each as (the photo's rectangle, the pane it is shown in): one, or
/// the two of a side by side view, which show the same frame. `window`: where the edit's zoom window was drawn.
pub(in crate::panels::detail) fn read(app: &mut LightcraftApp, resp: &Response, id: PhotoId, views: &[(Rect, Rect)], window: Option<DrawnWindow>) {
    app.eyedropper = None;
    if !armed(&app.ui.tool) || app.space_hand.is_some() || !(resp.hovered() || resp.dragged()) {
        return;
    }
    let Some(q) = resp.hover_pos().or(resp.interact_pointer_pos()) else { return };
    let Some(&(img, _)) = views.iter().find(|(img, pane)| pane.contains(q) && img.contains(q)) else { return };
    // the render on screen, read back from the GPU when it is drawn from there: the zoom window over the pointer, else
    // the whole frame
    let zoomed =
        window.filter(|w| w.shown.contains(q)).and_then(|w| Some((w.rect, w.origin, app.renderer.view_pixels(Slot::Region, id)?, Some(w.long))));
    let Some((shown, origin, view, long)) = zoomed.or_else(|| {
        super::super::main_fills_frame(app, id)
            .then(|| app.renderer.view_pixels(Slot::Main, id))
            .flatten()
            .map(|v| (fit_texture_rect(img, v.size), [0, 0], v, None))
    }) else {
        return;
    };
    if !shown.contains(q) {
        return;
    }
    let Some(mut patch) = magnifier::sample(&view.pixels, vec2((q.x - shown.min.x) / shown.width(), (q.y - shown.min.y) / shown.height())) else {
        return;
    };
    patch.pixel = [patch.pixel[0] + origin[0], patch.pixel[1] + origin[1]];
    if !view.current {
        // a stand-in for another look (still loading): the magnifier shows it, but its value would be the wrong colour
        patch.set_srgb(None);
    } else if let Some(display) = app.renderer.display() {
        // a monitor profile: what is on screen is the display's device values, turned back into sRGB for the value
        patch.set_srgb(patch.shown_rgb().and_then(|rgb| display.profile.device_pixel_to_srgb(rgb)));
    }
    let long = long.unwrap_or(view.pixels.width().max(view.pixels.height()));
    app.eyedropper = Some(Magnified { patch, at: q, long });
}

/// Draw the magnifier read by [`read`] (after the tools, so its cursor is the one that counts).
pub(in crate::panels::detail) fn paint(app: &LightcraftApp, ctx: &egui::Context) {
    if let Some(m) = &app.eyedropper {
        magnifier::paint(ctx, m.at, &m.patch);
    }
}

/// `ui.inspect` → `eyedropper`: the colour under an armed eyedropper's pointer.
pub(crate) fn to_json(app: &LightcraftApp) -> serde_json::Value {
    use serde_json::json;
    app.eyedropper.as_ref().map_or(serde_json::Value::Null, |m| {
        json!({
            "tool": app.ui.tool,
            "pixel": m.patch.pixel,
            "hex": m.patch.hex(),
            "name": m.patch.name(),
            "rgb": m.patch.rgb(),
        })
    })
}
