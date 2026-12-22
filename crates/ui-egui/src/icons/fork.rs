//! Drawing helpers of the fork's icons (`fork/merging.md`).

use egui::{Color32, Pos2, Shape, Stroke};

use super::Pen;

/// [`Icon::Background`]'s solid area: the frame's inside but for a head and shoulders, which stay hollow (whatever
/// is behind the icon shows through, in every theme). One mesh, so no seams; the hole's edge is stroked to smooth it.
pub(super) fn background_surround(pen: &Pen<'_>, color: Color32) {
    const LEFT: f32 = 3.0;
    const RIGHT: f32 = 17.0;
    // (head: centre y and radius; shoulders: a half disc standing on the frame's bottom)
    const HEAD: (f32, f32) = (7.5, 3.2);
    const BODY: (f32, f32) = (17.0, 5.8);
    let half = |y: f32, (cy, r): (f32, f32)| (r * r - (y - cy) * (y - cy)).max(0.0).sqrt();
    let width = |y: f32| {
        if (y - HEAD.0).abs() < HEAD.1 {
            half(y, HEAD)
        } else if y > BODY.0 - BODY.1 {
            half(y, BODY)
        } else {
            0.0
        }
    };
    const STEPS: u32 = 56;
    let mut mesh = egui::Mesh::default();
    for i in 0..STEPS {
        let at = |j: u32| LEFT + (RIGHT - LEFT) * j as f32 / STEPS as f32;
        let (top, bottom) = (at(i), at(i + 1));
        let (a, b) = (width(top), width(bottom));
        for (x0, x1, x2, x3) in [(LEFT, 10.0 - a, 10.0 - b, LEFT), (10.0 + a, RIGHT, RIGHT, 10.0 + b)] {
            let n = mesh.vertices.len() as u32;
            for (x, y) in [(x0, top), (x1, top), (x2, bottom), (x3, bottom)] {
                mesh.colored_vertex(pen.pt(x, y), color);
            }
            mesh.add_triangle(n, n + 1, n + 2);
            mesh.add_triangle(n, n + 2, n + 3);
        }
    }
    pen.p.add(Shape::mesh(mesh));
    let edge = Stroke::new(0.5 * pen.k, color);
    pen.p.circle_stroke(pen.pt(10.0, HEAD.0), (HEAD.1 + 0.2) * pen.k, edge);
    let shoulders: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = (180.0 + 180.0 * i as f32 / 24.0).to_radians();
            pen.pt(10.0 + (BODY.1 + 0.2) * a.cos(), BODY.0 + (BODY.1 + 0.2) * a.sin())
        })
        .collect();
    pen.p.add(Shape::line(shoulders, edge));
}
