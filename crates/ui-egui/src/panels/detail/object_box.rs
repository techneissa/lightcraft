//! Object masks' Rectangle mode (issue #490): a drag draws a box on the photo, and on release the object inside it is
//! selected (⌥: taken away). A plain click still adds or leaves out a part, in either mode.

use egui::{Color32, Pos2, Rect, Stroke, StrokeKind};
use lightcraft_develop::ObjectBox;

use super::super::geometry::CanvasMap;

/// The box a drag from `a` to `b` on screen draws, in the coordinates `map` speaks (a mask's): the box there around
/// all four of its corners, since on a straightened or turned photo a box on screen is turned on the photo. `None`: no
/// inside.
pub(crate) fn drawn_box(map: &CanvasMap, a: Pos2, b: Pos2, exclude: bool) -> Option<ObjectBox> {
    let r = Rect::from_two_pos(a, b);
    ObjectBox::around([r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].map(|q| map.norm(q)), exclude)
}

/// Least side, in screen points, of a box a drag draws: a shorter drag is a slip, not a box.
const MIN_SIDE: f32 = 4.0;

/// The drag on `resp`: the box shows while it is drawn; on release, its two corners on screen.
pub(in crate::panels::detail) fn drag(ui: &egui::Ui, resp: &egui::Response) -> Option<(Pos2, Pos2)> {
    let key = egui::Id::unique("objectBox");
    if resp.drag_started() {
        let from = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
        ui.data_mut(|d| match from {
            Some(a) => {
                d.insert_temp(key, (a, a));
            }
            None => {
                d.remove_temp::<(Pos2, Pos2)>(key);
            }
        });
    }
    // (the release frame reports `dragged()` too, so the last position is taken before the stop)
    if resp.dragged()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((a, _)) = ui.data(|d| d.get_temp::<(Pos2, Pos2)>(key))
    {
        ui.data_mut(|d| d.insert_temp(key, (a, q)));
    }
    let (a, b) = ui.data(|d| d.get_temp::<(Pos2, Pos2)>(key))?;
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove_temp::<(Pos2, Pos2)>(key));
        let r = Rect::from_two_pos(a, b);
        return (r.width() >= MIN_SIDE && r.height() >= MIN_SIDE).then_some((a, b));
    }
    if resp.dragged() {
        let r = Rect::from_two_pos(a, b);
        let p = ui.painter_at(resp.rect);
        p.rect_stroke(r, 0.0, Stroke::new(2.0, Color32::from_black_alpha(160)), StrokeKind::Middle);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Middle);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a straightened photo a box drawn on screen is turned on the photo: the box sent holds all four of its corners
    /// there, so it is larger than the box around the two corners the drag went between.
    #[test]
    fn a_box_on_a_straightened_photo_holds_all_its_corners() {
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.crop.geometry.angle = 15.0;
        d.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.15, y0: 0.15, x1: 0.85, y1: 0.85 };
        let frame = lightcraft_pipeline::geometry::Frame::with_lens(600, 400, &d, true, None);
        let map = CanvasMap::new(&frame, Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0))).for_mask(true);
        let (a, b) = (Pos2::new(200.0, 120.0), Pos2::new(380.0, 260.0));
        let got = drawn_box(&map, a, b, true).unwrap();
        assert!(got.exclude);
        let r = Rect::from_two_pos(a, b);
        for q in [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].map(|q| map.norm(q)) {
            assert!(q.x >= got.x0 - 1e-9 && q.x <= got.x1 + 1e-9 && q.y >= got.y0 - 1e-9 && q.y <= got.y1 + 1e-9, "{q:?} outside {got:?}");
        }
        let two = ObjectBox::around([map.norm(a), map.norm(b)], true).unwrap();
        assert!((got.x1 - got.x0) * (got.y1 - got.y0) > (two.x1 - two.x0) * (two.y1 - two.y0) + 1e-3, "{got:?} vs {two:?}");
    }
}
