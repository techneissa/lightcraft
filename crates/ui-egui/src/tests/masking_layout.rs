//! Check painted text as well as widget rectangles: custom painters can overflow a valid widget.

use egui::{Rect, pos2, vec2};
use serde_json::json;

use crate::{LightcraftApp, Services, headless::HeadlessView, i18n::Locale};

const LONG_NAME: &str = "The person standing beside the very long fence across the background";

fn text_shapes(shape: &egui::Shape, out: &mut Vec<egui::epaint::TextShape>) {
    match shape {
        egui::Shape::Text(text) => out.push(text.clone()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| text_shapes(s, out)),
        _ => {}
    }
}

fn panel(width: f32, scale: f32, locale: Locale, describe: bool) -> (Vec<egui::epaint::TextShape>, Vec<(String, Rect)>) {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.run("mask.add", json!({"kind": "subject", "name": LONG_NAME})).unwrap();
    app.ui.describe = describe.then(|| ("new".into(), LONG_NAME.repeat(4)));
    app.ui.detail_due = Some((100.0, 1));
    let photo = app.session.active().unwrap();
    let ctx = egui::Context::default();
    crate::i18n::set_language(locale);
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let mut texts = Vec::new();
    let mut widgets = Vec::new();
    for frame in 0..3 {
        let raw = HeadlessView::raw_input(vec2(width, 1600.0), scale, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                crate::panels::mask_list::pinned(&mut app, ui, photo);
                crate::panels::masking::show(&mut app, ui, photo);
            });
        });
        out.textures_delta.clear();
        texts.clear();
        for shape in &out.shapes {
            text_shapes(&shape.shape, &mut texts);
        }
        widgets = crate::widgets::take_registry(&ctx);
    }
    if describe {
        assert_eq!(app.ui.describe.as_ref().unwrap().1, LONG_NAME.repeat(4), "layout must not shorten the actual prompt");
    }
    crate::i18n::set_language(Locale::En);
    (texts, widgets)
}

#[test]
fn masking_tile_labels_fit_without_eliding_at_supported_panel_widths() {
    for locale in [Locale::En, Locale::De, Locale::PtBr] {
        for width in [250.0, 270.0, 330.0, 520.0] {
            for scale in [1.0, 2.0] {
                let (texts, widgets) = panel(width, scale, locale, false);
                for (kind, label) in [("background", "Background"), ("luminanceRange", "Luminance"), ("prompt", "Describe")] {
                    if kind == "prompt" && !lightcraft_engine::segment::Segmenter::AVAILABLE {
                        assert!(!widgets.iter().any(|(id, _)| id == "maskNew:prompt"));
                        continue;
                    }
                    crate::i18n::set_language(locale);
                    let label = crate::i18n::tr(label).to_string();
                    crate::i18n::set_language(Locale::En);
                    let tile = widgets.iter().find(|(id, _)| id == &format!("maskNew:{kind}")).unwrap().1;
                    let text = texts.iter().find(|t| t.galley.job.text == label && t.pos.y >= tile.top() && t.pos.y < tile.bottom()).unwrap();
                    assert!(!text.galley.elided, "{locale:?} {width} {label} should be readable in full");
                    assert!(
                        tile.shrink2(vec2(2.0, 0.0)).contains_rect(text.visual_bounding_rect()),
                        "{locale:?} {width} {scale}: {label} exceeds {tile:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn masking_long_names_and_describe_controls_stay_inside_the_panel() {
    for locale in [Locale::En, Locale::De, Locale::PtBr] {
        for width in [250.0, 270.0, 520.0] {
            let (texts, widgets) = panel(width, 2.0, locale, true);
            let row = widgets.iter().find(|(id, _)| id == "mask:1").unwrap().1;
            let name = texts.iter().find(|t| t.galley.job.text == LONG_NAME).unwrap();
            // (a long name wraps in its row, whole: fork issue #401)
            assert!(!name.galley.elided, "{locale:?} {width}: the mask's name is cut");
            assert!(
                Rect::from_min_max(pos2(row.left() + 44.0, row.top()), pos2(row.right() - 28.0, row.bottom()))
                    .contains_rect(name.visual_bounding_rect())
            );
            let field = widgets.iter().find(|(id, _)| id == "maskDescribe").unwrap().1;
            let button = widgets.iter().find(|(id, _)| id == "button:maskDescribeGo").unwrap().1;
            assert!(field.right() <= button.left(), "the prompt must not overlap Select");
            assert!(field.left() >= 24.0 && button.right() <= width - 22.0, "{locale:?} {width}: {field:?} {button:?}");
        }
    }
}

/// The kind buttons of Create New Mask fill the panel's width, at the default side bar and at a wide one: the
/// right-most tile ends where the panel's content does (within a gap), the columns are 4 then 7 (as many as fit; never three, never one
/// tile alone on the last row; four also at 268 pt, the default side bar with its scroll bar), and no label is cut.
#[test]
fn create_new_mask_tiles_follow_the_side_bars_width() {
    let mut columns = Vec::new();
    for width in [268.0, 282.0, 520.0] {
        let (texts, widgets) = panel(width, 1.0, Locale::En, false);
        let tiles: Vec<Rect> = widgets.iter().filter(|(id, _)| id.starts_with("maskNew:")).map(|(_, r)| *r).collect();
        assert_eq!(tiles.len(), 12);
        let left = tiles.iter().map(|r| r.left()).fold(f32::INFINITY, f32::min);
        let right = tiles.iter().map(|r| r.right()).fold(0.0, f32::max);
        let content_right = width - 6.0;
        assert!((left - 6.0).abs() < 0.5, "{width}: tiles start at {left}, expected 6.0");
        assert!(content_right - right < 8.0 && right <= content_right + 0.5, "{width}: tiles end at {right}, the panel at {content_right}");
        let first_row = tiles.iter().filter(|r| (r.top() - tiles[0].top()).abs() < 1.0).count();
        assert!(12 % first_row != 1, "{width}: a tile alone on the last row");
        columns.push(first_row);
        for (kind, label) in
            [("object", "Object"), ("background", "Background"), ("luminanceRange", "Luminance"), ("prompt", "Describe"), ("depthRange", "Depth")]
        {
            let tile = widgets.iter().find(|(id, _)| id == &format!("maskNew:{kind}")).unwrap().1;
            let text = texts.iter().find(|t| t.galley.job.text == label && t.pos.y >= tile.top() && t.pos.y < tile.bottom()).unwrap();
            assert!(!text.galley.elided, "{width}: {label} is cut");
        }
    }
    assert_eq!(columns, [4, 4, 7]);
}

/// A narrow panel in German, with a mask of three parts: nothing is painted past its edges.
#[test]
fn masking_text_stays_inside_a_narrow_german_panel() {
    let width = 250.0;
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.run("mask.add", json!({"kind": "linear", "name": LONG_NAME})).unwrap();
    app.run("mask.addComponent", json!({"op": "subtract", "kind": "radial"})).unwrap();
    app.run("mask.addComponent", json!({"op": "intersect", "kind": "linear"})).unwrap();
    app.run("mask.adjust", json!({"values": {"exposure": 0.5, "clarity": 10.0}})).unwrap();
    let photo = app.session.active().unwrap();
    let ctx = egui::Context::default();
    crate::i18n::set_language(Locale::De);
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let mut texts = Vec::new();
    for frame in 0..3 {
        let raw = HeadlessView::raw_input(vec2(width, 3200.0), 1.0, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                crate::panels::mask_list::pinned(&mut app, ui, photo);
                crate::panels::masking::show(&mut app, ui, photo);
            });
        });
        out.textures_delta.clear();
        texts.clear();
        for shape in &out.shapes {
            text_shapes(&shape.shape, &mut texts);
        }
        crate::widgets::take_registry(&ctx);
    }
    crate::i18n::set_language(Locale::En);
    assert!(texts.len() > 20, "the panel painted its text: {}", texts.len());
    for text in &texts {
        let bounds = text.visual_bounding_rect();
        assert!(bounds.left() >= -0.5 && bounds.right() <= width + 0.5, "{:?} is painted outside the panel: {bounds:?}", text.galley.job.text);
    }
}
