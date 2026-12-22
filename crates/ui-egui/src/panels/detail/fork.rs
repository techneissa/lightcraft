//! The fork's modules of the loupe (`fork/merging.md`).

use egui::{Color32, Pos2, Rect, pos2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, MaskShape};
use lightcraft_engine::media::QuickSource;
use lightcraft_geom::{Affine, Point};
use lightcraft_pipeline::geometry::Frame;
use serde_json::json;

use super::{
    CameraFull, CanvasMap, ToolView, Views, WindowCtx, WindowView, adjusting, ai_computing, all_masks_showable, depth_range_pick, overlay_mask,
};
use crate::LightcraftApp;
use crate::render::Slot;
use crate::state::RightPanel;

pub(super) mod placed;

#[path = "after_pane.rs"]
pub(super) mod after_pane;
#[path = "brush_outline.rs"]
pub(super) mod brush_outline;
#[path = "brush_panel.rs"]
pub(super) mod brush_panel;
#[path = "brush_preview.rs"]
pub(crate) mod brush_preview;
#[path = "brush_resize.rs"]
pub(crate) mod brush_resize;
// fork (issue #481): the Recolor entry's oval area
#[path = "color_swap_area.rs"]
pub(super) mod color_swap_area;
#[path = "describe_area.rs"]
pub(crate) mod describe_area;
#[path = "eyedropper.rs"]
pub(crate) mod eyedropper;
#[path = "film_bar.rs"]
pub(super) mod film_bar;
#[path = "find_overlay.rs"]
pub(super) mod find_overlay;
// fork (issue #526): off-photo fade for radial and linear gradient guides
#[path = "guide_fade.rs"]
pub(super) mod guide_fade;
#[path = "keep_color_area.rs"]
pub(super) mod keep_color_area;
#[path = "object_box.rs"]
pub(crate) mod object_box;
#[path = "object_remove.rs"]
pub(super) mod object_remove;
// fork: the people picker over the loupe (`fork/retouch-foundation.md`)
#[path = "people_picker.rs"]
pub(crate) mod people_picker;
// fork: the prefetch while culling (#224, #223)
#[path = "prefetch.rs"]
pub(super) mod prefetch;
/// Fork (issue #288): Relight's light on the photo.
#[path = "relight.rs"]
pub(super) mod relight;
/// Fork (issue #294): what ⌥ shows while a Relight control is dragged.
#[path = "relight_alt.rs"]
pub(super) mod relight_alt;

pub(super) struct LoupePaint<'a> {
    pub(super) photo: &'a lightcraft_catalog::Photo,
    pub(super) d: &'a DevelopSettings,
    pub(super) frame: &'a Frame,
    pub(super) map: &'a CanvasMap,
    /// The Lightroom-style crop's pan and angle while the photo is drawn moved under the fixed frame.
    pub(super) transform: Option<(egui::Vec2, f64)>,
    pub(super) id: PhotoId,
    pub(super) ppp: f32,
    pub(super) now: f64,
    pub(super) canvas: Rect,
    pub(super) img_rect: Rect,
    pub(super) main_area: Rect,
    pub(super) areas: &'a [Rect],
    pub(super) before_img: Rect,
    pub(super) before_target: Rect,
    pub(super) target_rect: Rect,
    pub(super) fullscreen: bool,
    pub(super) crop_tool: bool,
    pub(super) right: RightPanel,
    pub(super) split: bool,
    pub(super) show_before: bool,
    pub(super) split_view: bool,
    pub(super) native: [usize; 2],
    pub(super) aspect: f32,
    pub(super) navigating: bool,
    pub(super) hover_key: Option<(u64, String)>,
    pub(super) windows: &'a [(WindowView, crate::region::RegionView)],
    pub(super) window_ctx: &'a WindowCtx,
    /// The camera JPEG at full size asked for under the window renders ([`request_camera_full`]).
    pub(super) camera_full: CameraFull,
    pub(super) display_aspect: f32,
    /// The level of the finished full-size picture drawn for the After side (`None`: none, [`crate::full_picture`]).
    pub(super) full: Option<u8>,
}

/// Whether a brush is in use on the photo in the Detail view: `Some(false)` the Masking brush,
/// `Some(true)` the Remove tool's.
pub(crate) fn brush_in_use(app: &LightcraftApp) -> Option<bool> {
    brush_panel::active(app).filter(|_| matches!(app.ui.view, crate::state::ViewMode::Detail) && !app.ui.fullscreen)
}

/// The items of the loupe's photo menu: zoom commands and the grid's photo menu (also the person menu's Photo
/// submenu, `person_parts_menu::loupe_menu`).
pub(crate) fn photo_menu_items(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    crate::widgets::menu_button(ui, crate::i18n::tr("Zoom"), |ui| {
        for (label, cmd) in [("Fit", "view.zoomFit"), ("100%", "view.zoom100"), ("Zoom In", "view.zoomIn"), ("Zoom Out", "view.zoomOut")] {
            if ui.button(crate::i18n::tr(label)).clicked() {
                let _ = app.run(cmd, json!({}));
            }
        }
    });
    ui.separator();
    super::super::photo_menu::show(app, ui, id);
}

/// The view the pointer is in, as (its map, the photo's rectangle, its pane). Side by side / stacked, Before shows the
/// same frame, so a click in its view (white balance, colour samples, targeted adjustment) means the same point of the
/// photo. Zoomed in, a view's image reaches past its pane: what counts is the pane clicked. A click-zoom there centres
/// both views on the point clicked (#1742).
pub(super) fn pointer_view(resp: &egui::Response, tv: &ToolView, v: &Views) -> (CanvasMap, Rect, Rect) {
    let (img, pane) = match (tv.split, v.areas.first(), resp.interact_pointer_pos().or(resp.hover_pos())) {
        (true, Some(before), Some(q)) if before.contains(q) => (v.before_img, *before),
        _ => (v.img_rect, v.main_area),
    };
    (CanvasMap::new(tv.frame, img), img, pane)
}

/// A Portrait slider's effect map reads the faces, which a render carries only while some retouching is on (the slider
/// back at 0 turns it off): give `job` the photo's faces.
pub(in crate::panels) fn give_area_faces(
    app: &LightcraftApp,
    id: PhotoId,
    overlay: lightcraft_pipeline::Overlay,
    job: &mut lightcraft_engine::RenderJob,
) {
    if matches!(overlay, lightcraft_pipeline::Overlay::RetouchEffect { .. })
        && job.info.retouch.is_none()
        && let Some(found) = app.session.retouch_faces_of(id).found
    {
        job.key ^= found.input.fingerprint();
        job.info.retouch = Some(found.input.clone());
    }
}

/// Ask for the planes of the mask `tint` draws, beside the render `job` of `shown` (`slots`: where the ask goes, and the slot of
/// the render): a job that stops before the photo is finished and reads nothing back while the planes held are still the right
/// ones. Nothing is asked while the tint is hidden or a slider is dragged (the masks do not change under it; the tint is made
/// again when it stops).
pub(in crate::panels) fn request_planes(
    app: &mut LightcraftApp,
    (ask_slot, shown): (Slot, Slot),
    job: &lightcraft_engine::RenderJob,
    tint: Option<crate::mask_tint::TintSel>,
) {
    let Some(tint) = tint.filter(|_| app.ui.dragging_control.is_none()) else { return };
    // (asked once the photo's render is in: the ask finds the alphas and stages it kept. Asked beside it, the two ran at
    // once and each made everything, the noise model and every mask included: 2 s for a window at 100 %, issue #175)
    // A drag on a mask (a grip, or its feather) asks for a new render on every frame, so there is no such moment until the
    // pointer rests (#482): then it is asked beside the render, one ask at a time (a newer one would throw away the answer
    // on its way), each for the shape of its own frame.
    let dragging_mask = app.session.interaction.as_ref().is_some_and(|i| i.label == "Edit Mask");
    if app.renderer.is_pending(if dragging_mask { ask_slot } else { shown }) {
        return;
    }
    let Some(ask) = app.renderer.tints.ask(shown, job.photo, job.key, tint.pick) else { return };
    let alpha = job.clone().for_mask_planes(ask);
    app.renderer.tints.asked(shown, job.photo, job.key, tint.pick, alpha.key);
    app.renderer.request(ask_slot, alpha, 99);
}

/// `job`, a whole-frame render of `size` px, shrunk to the `drawn` size where that is smaller
/// ([`crate::region::display_fit`]).
pub(super) fn fitted(job: lightcraft_engine::RenderJob, drawn: [usize; 2], size: [usize; 2]) -> lightcraft_engine::RenderJob {
    match crate::region::display_fit(drawn, size) {
        Some([w, h]) => job.with_display_fit(w, h),
        None => job,
    }
}

/// `points` of the photo drawn at `r`, moved and turned with it.
pub(super) fn turned(points: [Pos2; 4], r: Rect, turn: Option<(egui::Vec2, f64)>) -> [Pos2; 4] {
    let Some((pan, angle)) = turn else { return points };
    let c = r.center() + pan;
    let xf = Affine::rotate_about(angle.to_radians(), Point::new(f64::from(c.x), f64::from(c.y)));
    points.map(|q| {
        let q = q + pan;
        let m = xf.apply(Point::new(f64::from(q.x), f64::from(q.y)));
        pos2(m.x as f32, m.y as f32)
    })
}

/// Where the picture `tex` of a view slot lies in the photo's frame as it is now ([`placed`]). A thumbnail that doesn't
/// say what it was made for shows the photo with its present crop.
pub(super) fn place_of(app: &LightcraftApp, (id, with_crop): (PhotoId, bool), tex: &crate::render::Tex, what: &str) -> placed::Place {
    let Some(photo) = app.session.catalog.photo(id) else { return placed::Place::Whole };
    let look = tex.look.or_else(|| {
        (what == "thumb" && !with_crop && tex.quick != Some(QuickSource::Embedded)).then(|| crate::render::Look::of(&photo.develop, true))
    });
    placed::place(photo, with_crop, look)
}

/// Whether the loupe's picture of `id` is of the frame shown now, so that a place in the frame is the same place in its
/// pixels (not the last picture before a crop or turn, whose replacement is on its way).
pub(super) fn main_fills_frame(app: &LightcraftApp, id: PhotoId) -> bool {
    let with_crop = app.ui.right != RightPanel::Crop || app.ui.fullscreen;
    app.renderer.textures.get(&Slot::Main).is_none_or(|t| t.photo != id || place_of(app, (id, with_crop), t, "render") == placed::Place::Whole)
}

/// Whether the mask overlay is drawn over the loupe's plain render ([`crate::mask_tint`]) instead of rendered into it: not in
/// the browser build (its renders run in workers that don't carry the masks' alphas). With a display profile too: the tint's
/// colour is converted for the monitor as the photo is ([`display_color`]). (Every Mac shows previews through its screen's
/// profile: rendering the tint there made `O`, the opacity and each mask switch render the photo again, issue #175.)
pub(super) fn tint_outside_render(_app: &LightcraftApp) -> bool {
    cfg!(not(target_arch = "wasm32"))
}

/// The overlay colour `c` (sRGB) as the monitor profile the photo is converted with shows it, so the tint drawn over the
/// converted photo has the colour chosen; `c` itself without a profile, or when it can't be converted.
fn display_color(app: &LightcraftApp, c: [u8; 3]) -> [u8; 3] {
    let Some(d) = app.renderer.display() else { return c };
    let mut px = lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[c[0], c[1], c[2], 255]] };
    match d.profile.from_srgb(&mut px) {
        Ok(()) => px.data.first().map_or(c, |p| [p[0], p[1], p[2]]),
        Err(_) => c,
    }
}

/// What the loupe asks of the masks for the view it paints this frame.
pub(crate) struct MaskTintAsk {
    /// The Masking panel is open and a mask has something to show: what the tint holds is kept for showing it again.
    pub open: bool,
    /// The tint to draw now (`None`: no overlay): the planes it is made from are asked for beside the photo's render, and
    /// only while it is shown.
    pub sel: Option<crate::mask_tint::TintSel>,
}

/// The mask overlay as [`view_overlay`] used to render it, now drawn over the photo: `sel` is what to draw. `render_overlay` is what [`view_overlay`] gave: any other diagnostic view takes the loupe.
pub(crate) fn mask_tint(app: &LightcraftApp, d: &DevelopSettings, frame: u64, render_overlay: lightcraft_pipeline::Overlay) -> MaskTintAsk {
    use crate::mask_tint::{Pick, TintSel};
    use lightcraft_pipeline::{MaskView, Overlay};
    let none = MaskTintAsk { open: false, sel: None };
    let preview_sig =
        app.ui.people_part_preview.filter(|p| app.session.active() == Some(p.photo)).and_then(|p| app.renderer.tints.preview_signature(p.photo));
    // (a selected mask that is hidden still shows its overlay: any mask with something in it opens the tint)
    let any = preview_sig.is_some() || d.masks.iter().any(|m| !m.components.is_empty());
    if !tint_outside_render(app) || app.ui.fullscreen || app.ui.right != RightPanel::Masking || !any {
        return none;
    }
    let (clip_shadows, clip_highlights) = crate::panels::clipping::effective_sides(app, frame);
    if render_overlay != Overlay::None || clip_shadows || clip_highlights {
        return MaskTintAsk { open: true, sel: None };
    }
    let (view, color) = (MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default(), display_color(app, app.ui.mask_overlay_color));
    let opacity = app.ui.mask_overlay_opacity.clamp(0.0, 100.0).round() as u8;
    // the same rule as `view_overlay`: a slider at work shows the effect, a live person-part preview first, then
    // the all-masks overlay, then the mask `overlay_mask` picks (O, the pointer on its pin or rows)
    let pick = if adjusting(app) || app.mask_effects_hidden() {
        None
    } else if let Some(sig) = preview_sig {
        Some(Pick::Preview(sig))
    } else if app.ui.mask_overlay_all && all_masks_showable(d, app.session.segmenter.busy()) {
        Some(Pick::All)
    } else {
        overlay_mask(app, d).filter(|m| !m.components.is_empty() && !ai_computing(app, m)).map(|m| Pick::One(m.id))
    };
    MaskTintAsk { open: true, sel: pick.map(|pick| TintSel { pick, view, color, opacity }) }
}

/// What the loupe shows over the photo, whether it is rendered into it ([`view_overlay`]) or drawn over it ([`mask_tint`]): the
/// mask overlay as [`lightcraft_pipeline::Overlay::Mask`] / `AllMasks`, as `view_overlay` gave it before it was drawn over the render.
#[cfg(test)]
pub(crate) fn shown_overlay(app: &LightcraftApp, d: &DevelopSettings, frame: u64) -> lightcraft_pipeline::Overlay {
    use crate::mask_tint::Pick;
    use lightcraft_pipeline::Overlay;
    let rendered = super::view_overlay(app, d, frame);
    match mask_tint(app, d, frame, rendered).sel {
        Some(sel) if rendered == Overlay::None => match sel.pick {
            Pick::One(id) => Overlay::Mask { id: id.min(u32::from(u16::MAX)) as u16, view: sel.view, color: sel.color, opacity: sel.opacity },
            Pick::All => Overlay::AllMasks { view: sel.view, color: sel.color, opacity: sel.opacity },
            Pick::Preview(_) => rendered,
        },
        _ => rendered,
    }
}

/// The clipping overlay: the pixels of the loupe photo clipped at black (blue) and at white (red),
/// for the sides that are on (a toggle, or the pointer resting on its histogram triangle).
pub(super) fn clipping_overlay(app: &mut LightcraftApp, ctx: &egui::Context, p: &egui::Painter, r: Rect) {
    use crate::panels::clipping::{ClipOverlay, effective_sides, overlay_image};
    let (shadows, highlights) = effective_sides(app, ctx.cumulative_frame_nr());
    if !shadows && !highlights {
        return;
    }
    let Some((photo, key, size)) = app.renderer.textures.get(&Slot::Main).map(|t| (t.photo, t.key, t.size)) else { return };
    if !main_fills_frame(app, photo) {
        return;
    }
    let made_for = (key, size, shadows, highlights);
    if app.renderer.clip_overlay.as_ref().is_none_or(|o| o.made_for != made_for) {
        let Some(view) = app.renderer.view_pixels(Slot::Main, photo) else { return };
        let img = overlay_image(&view.pixels, shadows, highlights);
        match app.renderer.clip_overlay.as_mut() {
            Some(o) => {
                o.tex.set(img, egui::TextureOptions::NEAREST);
                o.made_for = made_for;
            }
            None => {
                let tex = ctx.load_texture("clipping-overlay", img, egui::TextureOptions::NEAREST);
                app.renderer.clip_overlay = Some(ClipOverlay { made_for, tex });
            }
        }
    }
    if let Some(o) = &app.renderer.clip_overlay {
        p.image(o.tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

/// Keep the tint's live preview of the person parts the menu points at up to date.
pub(super) fn person_part_preview(app: &mut LightcraftApp, id: PhotoId, d: &DevelopSettings, frame: &Frame) {
    if tint_outside_render(app) && !app.ui.fullscreen && app.ui.right == RightPanel::Masking {
        match crate::panels::person_parts_menu::preview_plane(app, id, d, frame, app.renderer.tints.preview_signature(id)) {
            Some((sig, Some((w, h, alpha)))) => app.renderer.tints.set_preview(id, sig, w, h, alpha),
            Some((_, None)) => {}
            None => app.renderer.tints.clear_preview(),
        }
    } else {
        app.renderer.tints.clear_preview();
    }
}

/// The loupe's right-click menus that come before the photo's: a brush's panel, a person's menu. True when one of them has
/// the click.
pub(super) fn brush_or_person_menu(app: &mut LightcraftApp, resp: &egui::Response, id: PhotoId, map: &CanvasMap, d: &DevelopSettings) -> bool {
    // with a brush in use the right-click opens the brush panel instead (Alt+right-drag resizes the brush)
    if let Some(remove) = brush_panel::active(app) {
        if !resp.ctx.input(|i| i.modifiers.alt) {
            egui::Popup::context_menu(resp)
                .close_behavior(crate::widgets::context_menu_close(resp, egui::PopupCloseBehavior::CloseOnClickOutside))
                .show(|ui| brush_panel::show(app, ui, remove));
        }
        return true;
    }
    crate::panels::person_parts_menu::loupe_menu(app, resp, id, map, d)
}

/// A click with one of Recolor's eyedroppers. True while one is armed: it then has the photo.
pub(super) fn recolor_pick(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, tv: &ToolView, v: &Views) -> bool {
    let Some(target) = crate::panels::mask_recolor::pick_target(&app.ui.tool) else { return false };
    // Recolor's eyedroppers (Masking): a click sets the selected mask's colour, or its Colour to Replace, from
    // that point (kept on the photo), read where the mask's Recolor works (#555)
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        let n = pointer_view(resp, tv, v).0.norm(q);
        let mut p = json!({"x": n.x.clamp(0.0, 1.0), "y": n.y.clamp(0.0, 1.0), "target": target});
        eyedropper::read_at(app, &mut p);
        if let Err(e) = app.run("mask.recolorPick", p) {
            app.toast(ui.ctx(), e);
        }
        app.ui.tool.clear();
    }
    true
}

/// What a selected range mask shows in place of the overlay: ⌥ over its colour range, or the depth map.
pub(super) fn range_overlay(app: &LightcraftApp, d: &DevelopSettings, frame: u64) -> Option<lightcraft_pipeline::Overlay> {
    use lightcraft_pipeline::Overlay;
    // Color Range mask ⌥ view (fork, issue #491): replaces the red overlay while ⌥ is over/dragging its sliders
    if let Some(o) = crate::panels::masking::color_range_overlay(app, d, frame) {
        return Some(o);
    }
    // Depth Range "Show Depth Map": greyscale depth map with the selected range tinted by the mask overlay colour
    if app.ui.right == RightPanel::Masking
        && app.ui.mask_depth_map
        && !adjusting(app)
        && let Some(id) = app.session.active_mask
        && let Some(m) = d.masks.iter().find(|m| m.id == id && m.components.iter().any(|c| matches!(c.shape, MaskShape::DepthRange { .. })))
    {
        return Some(Overlay::DepthMap {
            id: m.id.min(u16::MAX as u32) as u16,
            color: app.ui.mask_overlay_color,
            opacity: app.ui.mask_overlay_opacity.clamp(0.0, 100.0).round() as u8,
        });
    }
    None
}

/// A click with the eyedropper of Depth Range, Recolor or Keep Color. True while one is armed: it then has the photo.
pub(super) fn range_or_color_pick(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap) -> bool {
    if app.ui.tool == "depthRange" {
        depth_range_pick(app, ui, resp, map, |_| false);
        return true;
    }
    if let Some((index, side)) = crate::panels::edit::color_swap_pick_target(&app.ui.tool) {
        if resp.clicked()
            && let Some(q) = resp.interact_pointer_pos()
        {
            let n = map.norm(q);
            let to = side == crate::panels::edit::ColorSwapSide::To;
            let mut p = json!({"x": n.x, "y": n.y, "target": if to { "to" } else { "from" }});
            if let Some(i) = index {
                p["index"] = json!(i);
            }
            eyedropper::read_at(app, &mut p);
            let run = app.run("colorSwap.pick", p);
            match run {
                Ok(r) => app.ui.color_swap = r["index"].as_u64().map_or(app.ui.color_swap, |i| i as usize),
                Err(e) => app.toast(ui.ctx(), e),
            }
            app.ui.tool.clear();
        }
        return true;
    }
    if let Some(index) = crate::panels::edit::keep_color_pick_target(&app.ui.tool) {
        if resp.clicked()
            && let Some(q) = resp.interact_pointer_pos()
        {
            let n = map.norm(q);
            // (a kept colour's own eyedropper sets that colour; the empty colour's replaces the list, ⇧-click adds)
            let add = index.is_none() && ui.input(|i| i.modifiers.shift);
            let mut p = json!({"x": n.x, "y": n.y, "add": add});
            if let Some(i) = index {
                p["index"] = json!(i);
            }
            eyedropper::read_at(app, &mut p);
            if let Err(e) = app.run("keepColor.pick", p) {
                app.toast(ui.ctx(), e);
            }
            if !add {
                app.ui.tool.clear();
            }
        }
        return true;
    }
    false
}

/// ⌥ over the photo shows what Keep Color or the Recolor entry in use reaches (#460, #492).
pub(super) fn color_reach_hover(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response) {
    if let Some(id) = app.session.active() {
        let d = app.session.develop_of(id).unwrap_or_default();
        crate::panels::edit::keep_color_hover(app, ui, resp, &d);
    }
    crate::panels::edit::color_swap_hover(app, ui, resp);
}
