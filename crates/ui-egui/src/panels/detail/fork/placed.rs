//! Where a picture made for another crop, turn or flip of the photo belongs in the frame the loupe shows now (#567).
//!
//! The loupe keeps the last picture up until the next render lands, which takes seconds where a crop needs the full-size
//! original. The Crop tool shows the photo uncropped and unturned, so on finishing a crop that last picture is of another
//! frame: fitted into the new one it showed the whole photo, squeezed and level, until the render came. Its pixels are the
//! right ones, though; drawn where they belong in the frame, only the sharpness changes when the render replaces them.

use egui::{Color32, Pos2, Rect, pos2, vec2};
use lightcraft_catalog::Photo;
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Point;
use lightcraft_pipeline::geometry::Frame;

use crate::render::Look;

/// How a picture lies in the photo's present frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::panels::detail) enum Place {
    /// It is of this very frame: it covers it.
    Whole,
    /// It is of another one: where its corners go (top left, top right, bottom right, bottom left of the picture), with
    /// the frame running from 0 to 1 both ways.
    Corners([Point; 4]),
}

/// Where a picture with `look` lies in the frame of `photo` as it is now (`with_crop`: its crop applied, as everywhere
/// but in the Crop tool). A picture that doesn't say what it was made for is taken for one of this frame. The lens and
/// perspective corrections are the photo's present ones for both: a slider of theirs keeps its last picture in place
/// while the next one renders.
pub(in crate::panels::detail) fn place(photo: &Photo, with_crop: bool, look: Option<Look>) -> Place {
    let d = &*photo.develop;
    let Some(look) = look.filter(|l| !l.same_frame(d, with_crop)) else { return Place::Whole };
    // (only what a frame reads: a copy of the settings would copy every stroke of every mask)
    let made_for = DevelopSettings {
        process: d.process,
        geometry: d.geometry.clone(),
        optics: d.optics,
        disabled_sections: d.disabled_sections.clone(),
        crop: look.crop,
        orientation: look.orientation,
        ..Default::default()
    };
    let (w, h) = (photo.width.max(1) as usize, photo.height.max(1) as usize);
    let lens = photo.embedded_lens.as_deref();
    let to_photo = Frame::with_lens(w, h, &made_for, look.with_crop, lens).out_to_norm(1, 1);
    let to_frame = Frame::with_lens(w, h, d, with_crop, lens).norm_to_out(1, 1);
    let corners = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(x, y)| {
        let p = to_photo.apply(Point::new(x, y));
        // from the photo as it was turned then to as it is turned now
        let (x, y) = look.orientation.inverse().map(p.x, p.y, 1.0, 1.0);
        let (x, y) = d.orientation.map(x, y, 1.0, 1.0);
        to_frame.apply(Point::new(x, y))
    });
    let whole = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    if corners.iter().zip(whole).all(|(c, (x, y))| (c.x - x).abs() < 1e-6 && (c.y - y).abs() < 1e-6) {
        return Place::Whole;
    }
    Place::Corners(corners)
}

impl Place {
    /// The picture's corners on screen, with the photo's frame drawn at `r`.
    pub(in crate::panels::detail) fn on_screen(&self, r: Rect) -> [Pos2; 4] {
        match self {
            Place::Whole => [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()],
            Place::Corners(c) => c.map(|c| r.min + vec2(c.x as f32 * r.width(), c.y as f32 * r.height())),
        }
    }
}

/// Draw the whole texture `tex` with its corners (top left, top right, bottom right, bottom left) at `corners`.
pub(in crate::panels::detail) fn draw(p: &egui::Painter, tex: egui::TextureId, corners: [Pos2; 4]) {
    let mut mesh = egui::Mesh::with_texture(tex);
    for (pos, uv) in corners.into_iter().zip([pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)]) {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: Color32::WHITE });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    p.add(egui::Shape::mesh(mesh));
}
