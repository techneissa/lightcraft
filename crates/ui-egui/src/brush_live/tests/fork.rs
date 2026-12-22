//! Tests of the fork's own code in the parent module.

use super::*;

/// The live stroke, painted frame by frame at the output's resolution, is the mask the pipeline
/// builds from the committed stroke (feather, flow, density and pen pressure included).
#[test]
fn incremental_stamping_equals_the_committed_mask() {
    use lightcraft_develop::{BrushStroke, MaskShape};
    use lightcraft_pipeline::{
        geometry::Frame,
        masks::{brush_dabs, shape_alpha},
    };
    use lightcraft_raster::{Plane, Rgb32f};

    let (w, h) = (160, 90);
    let frame = Frame::new(w, h, &Default::default(), true);
    let pts = [(0.1, 0.2), (0.3, 0.7), (0.32, 0.72), (0.6, 0.3), (0.9, 0.8)];
    for (feather, flow, density, pressure) in [(0.0, 100.0, 100.0, vec![]), (70.0, 35.0, 80.0, vec![0.3, 0.5, 0.6, 1.0, 0.8])] {
        let stroke = BrushStroke {
            points: pts.iter().map(|(x, y)| Point::new(*x, *y)).collect(),
            size: 0.06,
            feather,
            flow,
            density,
            pressure: pressure.into(),
            ..Default::default()
        };
        let committed =
            shape_alpha(&MaskShape::Brush { strokes: vec![stroke.clone()] }, &frame, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
        let bd = brush_dabs(&stroke, &frame, w, h);
        let live = LiveParams {
            clip: Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)),
            scale: 1.0,
            r: bd.r as f32,
            hard: bd.hard as f32,
            flow: bd.flow,
            density: bd.density,
            per_radius: frame.brush_flow_per_radius,
            by_stroke: bd.feather_by_stroke,
            color: [255, 0, 0],
            opacity: 1.0,
        };
        let to_out = frame.norm_to_out(w, h);
        let screen: Vec<Pos2> = stroke.points.iter().map(|p| to_out.apply(*p)).map(|q| pos2(q.x as f32, q.y as f32)).collect();
        let mut steps = LiveStroke::new(live);
        for n in 1..=screen.len() {
            steps.stamp(&screen[..n], &stroke.pressure[..n.min(stroke.pressure.len())]);
        }
        let worst = steps.plane().iter().zip(&committed.data).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-5, "feather {feather}: live and committed coverage differ by {worst}");
        assert!(committed.data.iter().any(|v| *v > 0.5));
    }
}

/// Auto Mask: the live stroke, painted frame by frame over the picture at the output's resolution, is the mask the
/// pipeline builds from the committed stroke (issue #280): along a blurred edge with grain, the centre slipping
/// over it.
#[test]
fn auto_mask_live_stroke_equals_the_committed_mask() {
    use lightcraft_color::transfer::srgb_to_linear;
    use lightcraft_develop::{BrushStroke, MaskShape};
    use lightcraft_pipeline::{
        geometry::Frame,
        local::log_lum,
        masks::{brush_dabs, shape_alpha},
    };
    use lightcraft_raster::Rgb32f;

    let (w, h) = (200usize, 120usize);
    // dark on the left, light on the right, the edge at x = 100 blurred over a few pixels
    let px: Vec<Color32> = (0..h)
        .flat_map(|y| {
            (0..w).map(move |x| {
                let t = 1.0 / (1.0 + (-(x as f32 + 0.5 - 100.0)).exp());
                let n = ((x * 7 + y * 13) % 11) as f32 - 5.0;
                let v = |a: f32, b: f32| (a + (b - a) * t + n).clamp(0.0, 255.0) as u8;
                Color32::from_rgb(v(60.0, 200.0), v(70.0, 190.0), v(90.0, 150.0))
            })
        })
        .collect();
    let guide = auto::Guide::new(&ColorImage::new([w, h], px.clone()));
    let lin = Rgb32f::from_fn(w, h, |x, y| {
        let c = px[y * w + x];
        [c.r(), c.g(), c.b()].map(|v| srgb_to_linear(v as f32 / 255.0))
    });
    let log_l = lin.map(log_lum);
    let frame = Frame::new(w, h, &Default::default(), true);
    let points = (0..=10).map(|k| Point::new(if k % 2 == 0 { 0.43 } else { 0.515 }, 0.1 + 0.08 * k as f64)).collect();
    let stroke = BrushStroke { points, size: 0.06, feather: 50.0, flow: 80.0, auto_mask: true, ..Default::default() };
    let committed = shape_alpha(&MaskShape::Brush { strokes: vec![stroke.clone()] }, &frame, w, h, &lin, &log_l, 0.0, None);
    let bd = brush_dabs(&stroke, &frame, w, h);
    let clip = Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
    let live = LiveParams {
        clip,
        scale: 1.0,
        r: bd.r as f32,
        hard: bd.hard as f32,
        flow: bd.flow,
        density: bd.density,
        per_radius: frame.brush_flow_per_radius,
        by_stroke: bd.feather_by_stroke,
        color: [255, 0, 0],
        opacity: 1.0,
    };
    let to_out = frame.norm_to_out(w, h);
    let screen: Vec<Pos2> = stroke.points.iter().map(|p| to_out.apply(*p)).map(|q| pos2(q.x as f32, q.y as f32)).collect();
    let mut steps = LiveStroke::new(live);
    for n in 1..=screen.len() {
        steps.stamp_with(&screen[..n], &[], Some(AutoCtx { guide: &guide, img_rect: clip, long: w as f32 }));
    }
    let worst = steps.plane().iter().zip(&committed.data).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 1e-4, "live and committed Auto Mask coverage differ by {worst}");
    // (the dark side is painted, the light side is not)
    let (dark, light) = (committed.get(90, 60), committed.get(108, 60));
    assert!(dark > 0.9 && light < 0.01, "{dark} {light}");
}

/// Auto Mask while painting: a stroke started on one surface does not paint the surface next to
/// it, however far the brush reaches over.
#[test]
fn auto_mask_keeps_the_live_stroke_on_its_surface() {
    // a 400 x 200 picture: grey on the left half, red on the right
    let px =
        (0..200).flat_map(|_| (0..400).map(|x| if x < 200 { Color32::from_rgb(120, 120, 120) } else { Color32::from_rgb(200, 40, 40) })).collect();
    let guide = auto::Guide::new(&ColorImage::new([400, 200], px));
    let img_rect = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));
    let ctx = || Some(AutoCtx { guide: &guide, img_rect, long: 400.0 });
    // dabs of radius 30 along a grey line that ends 10 px short of the border at x = 200: the
    // last dab reaches 20 px over it
    let pts = [pos2(120.0, 100.0), pos2(190.0, 100.0)];
    let mut plain = LiveStroke::new(LiveParams { r: 30.0, hard: 20.0, ..params() });
    plain.stamp(&pts, &[]);
    let mut auto_stroke = LiveStroke::new(LiveParams { r: 30.0, hard: 20.0, ..params() });
    auto_stroke.stamp_with(&pts, &[], ctx());
    assert!(plain.coverage(205, 100) > 0.9, "without Auto Mask the brush paints over the border");
    assert!(auto_stroke.coverage(180, 100) > 0.9, "the starting surface is painted");
    assert!(auto_stroke.coverage(205, 100) < 0.05, "the next surface is not: {}", auto_stroke.coverage(205, 100));
    // a dab centred on the other surface takes that one as its reference
    auto_stroke.stamp_with(&[pts[0], pts[1], pos2(260.0, 100.0)], &[], ctx());
    assert!(auto_stroke.coverage(250, 100) > 0.9);
    assert!(auto_stroke.coverage(195, 100) > 0.9, "(the grey side stays painted)");
}
