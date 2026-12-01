//! An edit renders only the tiles it changed (issue #111): with a view's stages, a spot edit recomputes the tiles under
//! the spot and as far as each later stage spreads them, and the result has the bits of a whole render. Anything else
//! (a global slider) renders the whole frame.

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, Spot, SpotMode};
use lightcraft_geom::Point;
use lightcraft_gpu::tiles_rendered;
use lightcraft_pipeline::{RenderRequest, SourceInfo, StageCache};
use lightcraft_raster::{Rgb32f, Rgba8};

fn gpu() -> bool {
    let ok = lightcraft_gpu::available();
    if !ok {
        let why = lightcraft_gpu::unavailable_reason().unwrap_or_default();
        assert!(!why.contains("kernels failed to build"), "{why}");
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
    }
    ok
}

fn scene(w: usize, h: usize) -> Arc<Rgb32f> {
    Arc::new(lightcraft_scenes::demo_library()[0].render(w, h))
}

fn spot(mode: SpotMode, x: f64, y: f64) -> Spot {
    Spot {
        mode,
        points: vec![Point::new(x, y)],
        size: 0.012,
        feather: 50.0,
        opacity: 100.0,
        source_offset: Some(Point::new(0.03, 0.0)),
        ..Default::default()
    }
}

/// Every plane the per-pixel stage reads: the highlights / shadows base, clarity, texture, the sharpening band, both
/// noise reductions, and a gradient mask (which does not read the image).
fn planes(s: &mut DevelopSettings) {
    s.light.exposure = 0.2;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 20.0;
    s.effects.texture = 15.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
    s.vignette.amount = -20.0;
    s.grain.amount = 15.0;
    s.masks.push(Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 0.6) },
            invert: false,
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.4, ..Default::default() },
        ..Default::default()
    });
}

/// A view's renders of one photo: each edit's result, the tiles its per-pixel stage computed, and the same settings
/// rendered whole (no stages) to compare with.
struct View {
    src: Arc<Rgb32f>,
    info: SourceInfo,
    req: RenderRequest,
    cache: StageCache,
    tiles: usize,
    /// What the last render with the stages said it changed.
    note: Option<lightcraft_gpu::FrameNote>,
}

impl View {
    fn new(w: usize, h: usize, fit: usize) -> View {
        let src = scene(w, h);
        View {
            src,
            info: SourceInfo { raw: true, ..Default::default() },
            req: RenderRequest::fit(fit, fit),
            cache: StageCache::default(),
            tiles: 0,
            note: None,
        }
    }

    /// Render `s` with the view's stages: (tiles computed, the image), checked against a whole render.
    fn render(&mut self, s: &DevelopSettings, what: &str) -> (usize, Rgba8) {
        let before = tiles_rendered();
        let img = lightcraft_gpu::render(&self.src, &self.info, s, &self.req, Some(&self.cache)).expect("gpu").image;
        let tiles = tiles_rendered() - before;
        self.note = lightcraft_gpu::take_frame_note();
        let whole = lightcraft_gpu::render(&self.src, &self.info, s, &self.req, None).expect("gpu").image;
        let differ = img.data.iter().zip(&whole.data).filter(|(a, b)| a != b).count();
        assert!(differ == 0, "{what}: {differ} pixels differ from a whole render");
        self.tiles = img.width.div_ceil(lightcraft_gpu::TILE) * img.height.div_ceil(lightcraft_gpu::TILE);
        (tiles, img)
    }
}

#[test]
fn a_spot_edit_renders_only_the_tiles_it_reaches_with_a_whole_render_s_pixels() {
    if !gpu() {
        return;
    }
    // (a loupe's size: the highlights / shadows base reaches about 250 px at it)
    let mut v = View::new(2800, 1867, 2560);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.spots = vec![spot(SpotMode::Heal, 0.2, 0.3), spot(SpotMode::Clone, 0.7, 0.6), spot(SpotMode::Remove, 0.5, 0.8)];
    let (first, _) = v.render(&s, "first render");
    let all = v.tiles;
    assert_eq!(first, all, "the first render is whole");
    let small = |n: usize, what: &str| {
        assert!(n > 0 && n * 3 < all, "{what}: {n} of {all} tiles");
    };
    s.spots.push(spot(SpotMode::Heal, 0.4, 0.45));
    let (n, _) = v.render(&s, "add");
    small(n, "add");
    s.spots[3].points[0].x += 0.03;
    let (n, _) = v.render(&s, "move");
    small(n, "move");
    s.spots[3].size = 0.02;
    let (n, _) = v.render(&s, "resize");
    small(n, "resize");
    let shown = s.clone();
    s.spots[1].hidden = true;
    let (n, _) = v.render(&s, "hide");
    small(n, "hide");
    s.spots.remove(0);
    let (n, _) = v.render(&s, "delete");
    small(n, "delete");
    s = shown;
    let (n, _) = v.render(&s, "undo the delete and the hide");
    // (two spots come back at once, each as far as the joint colour noise reduction reaches, about 170 px here)
    assert!(n > 0 && n * 2 < all, "undo: {n} of {all} tiles");
    let (n, _) = v.render(&s, "the same settings again");
    assert_eq!(n, 0, "nothing changed, nothing rendered");
    s.light.exposure = 0.5;
    let (n, _) = v.render(&s, "a global slider");
    assert_eq!(n, all, "a global slider renders everything");
    s.spots.push(spot(SpotMode::Remove, 0.8, 0.2));
    let (n, _) = v.render(&s, "a spot after the slider");
    small(n, "a spot after the slider");
}

/// Dehaze reads the whole frame's airlight: a spot that moves it renders everything, one that doesn't renders its
/// tiles; both give a whole render's pixels.
#[test]
fn dehaze_follows_the_airlight() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1200, 800, 1000);
    let mut s = DevelopSettings::default();
    s.effects.dehaze = 30.0;
    s.light.shadows = 20.0;
    s.spots = vec![spot(SpotMode::Heal, 0.3, 0.3)];
    v.render(&s, "first render");
    for (i, (x, y)) in [(0.6, 0.5), (0.1, 0.9), (0.85, 0.15)].into_iter().enumerate() {
        s.spots.push(spot(SpotMode::Clone, x, y));
        let (n, _) = v.render(&s, &format!("spot {i}"));
        assert!(n > 0 && n <= v.tiles, "spot {i}: {n} tiles");
    }
}

/// A zoomed window keeps its own tiles: a spot inside it renders only part of the window.
#[test]
fn a_window_renders_only_the_tiles_a_spot_reaches() {
    if !gpu() {
        return;
    }
    let mut v = View::new(2400, 1600, 2400);
    v.req.window = Some(lightcraft_pipeline::PixelWindow { x: 400, y: 300, w: 1600, h: 1000 });
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.spots = vec![spot(SpotMode::Heal, 0.45, 0.45)];
    let (first, _) = v.render(&s, "the window");
    s.spots.push(spot(SpotMode::Heal, 0.55, 0.5));
    let (n, _) = v.render(&s, "a spot in the window");
    assert!(n > 0 && n * 2 < first, "{n} of {first} tiles");
}

/// The incremental result stays within the GPU / CPU equivalence bounds of the CPU's whole render.
#[test]
fn the_incremental_result_matches_the_cpu() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1200, 800, 900);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.spots = vec![spot(SpotMode::Heal, 0.3, 0.4)];
    v.render(&s, "first");
    s.spots.push(spot(SpotMode::Heal, 0.6, 0.5));
    s.spots[0].points[0].y += 0.05;
    let (_, img) = v.render(&s, "two edits");
    let cpu = lightcraft_pipeline::render(&v.src, &v.info, &s, &v.req).image;
    let (mut sum, mut max) = (0u64, 0u8);
    for (p, q) in img.data.iter().zip(&cpu.data) {
        for c in 0..3 {
            let d = p[c].abs_diff(q[c]);
            sum += d as u64;
            max = max.max(d);
        }
    }
    let mean = sum as f64 / (img.data.len() * 3) as f64;
    assert!(mean < 0.5 && max <= 3, "mean {mean:.4} LSB, max {max} LSB");
}

/// A mask that reads the image (a luminance range) is kept out of stage 1: every edit renders whole, and right.
#[test]
fn a_mask_that_reads_the_image_renders_whole() {
    if !gpu() {
        return;
    }
    let mut v = View::new(900, 600, 800);
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            shape: MaskShape::LuminanceRange { lo: 0.2, hi: 0.8, lo_feather: 0.2, hi_feather: 0.2 },
            invert: false,
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.5, ..Default::default() },
        ..Default::default()
    });
    s.spots = vec![spot(SpotMode::Heal, 0.3, 0.4)];
    v.render(&s, "first");
    s.spots.push(spot(SpotMode::Heal, 0.6, 0.5));
    let (n, _) = v.render(&s, "a spot");
    assert_eq!(n, v.tiles);
}

/// Each render with stages says which output it started from and the rectangles it changed; outside them the pixels
/// are the earlier output's (what the loupe would upload).
#[test]
fn a_render_says_what_it_changed() {
    if !gpu() {
        return;
    }
    let mut v = View::new(2800, 1867, 2560);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.spots = vec![spot(SpotMode::Heal, 0.3, 0.3)];
    let (_, before) = v.render(&s, "first");
    let first = v.note.clone().expect("a note");
    assert_eq!(first.changed, None, "the first render is whole");
    s.spots.push(spot(SpotMode::Heal, 0.7, 0.6));
    let (_, after) = v.render(&s, "a spot");
    let note = v.note.clone().expect("a note");
    let (from, rects) = note.changed.expect("started from the first render");
    assert_eq!(from, first.frame);
    assert_ne!(note.frame, first.frame);
    let inside = |x: usize, y: usize| rects.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]);
    let w = after.width;
    let outside = (0..after.data.len()).filter(|i| !inside(i % w, i / w)).filter(|i| after.data[*i] != before.data[*i]).count();
    assert_eq!(outside, 0, "pixels outside the changed rectangles differ");
    assert!(after.data != before.data, "the spot changed something");
}

fn brush_stroke(x0: f64, y0: f64, x1: f64, y1: f64, size: f64, erase: bool) -> lightcraft_develop::BrushStroke {
    lightcraft_develop::BrushStroke {
        points: vec![Point::new(x0, y0), Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1) + 0.01), Point::new(x1, y1)].into(),
        size,
        feather: 50.0,
        flow: 100.0,
        density: 100.0,
        erase,
        ..Default::default()
    }
}

/// Issue #416: a brush stroke (add, erase, undo, new brush mask, zoomed window — even alongside
/// image-reading luminance/color range masks and global Clarity/Texture/Sharpen/Highlights)
/// finishes only the tiles the stroke reaches and equals a whole render bit for bit (`max == 0`).
#[test]
fn a_brush_stroke_renders_only_its_tiles_with_a_whole_renders_pixels() {
    if !gpu() {
        return;
    }
    let mut v = View::new(2800, 1867, 2560);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.masks.clear();
    // 5 masks: brush, linear, radial, luminance range, color range (the last two read the image).
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![brush_stroke(0.12, 0.15, 0.22, 0.18, 0.025, false)] },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.9, contrast: 15.0, clarity: 20.0, texture: 15.0, ..Default::default() },
        ..Default::default()
    });
    s.masks.push(Mask {
        id: 2,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.4) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -0.4, ..Default::default() },
        ..Default::default()
    });
    s.masks.push(Mask {
        id: 3,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.75, 0.35), rx: 0.15, ry: 0.15, angle: 0.0, feather: 50.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { shadows: 25.0, ..Default::default() },
        ..Default::default()
    });
    s.masks.push(Mask {
        id: 4,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::LuminanceRange { lo: 0.4, hi: 1.0, lo_feather: 0.2, hi_feather: 0.2 },
        }],
        adjust: lightcraft_develop::LocalAdjustments { highlights: -20.0, ..Default::default() },
        ..Default::default()
    });
    s.masks.push(Mask {
        id: 5,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::ColorRange { samples: vec![[0.5, 0.02, -0.02]], refine: 50.0, tuning: None },
        }],
        adjust: lightcraft_develop::LocalAdjustments { saturation: 20.0, ..Default::default() },
        ..Default::default()
    });

    let (first, before) = v.render(&s, "first render");
    let all = v.tiles;
    assert_eq!(first, all, "first render is whole");
    let first_note = v.note.clone().expect("first frame note");

    // 1. Add a brush stroke
    let add = brush_stroke(0.55, 0.55, 0.65, 0.58, 0.025, false);
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(add);
    }
    let (n, after_add) = v.render(&s, "add brush stroke");
    assert!(n > 0 && n * 4 < all, "add stroke rendered {n} of {all} tiles");
    let note = v.note.clone().expect("add note");
    let (from, rects) = note.changed.expect("add stroke started from first render");
    assert_eq!(from, first_note.frame);
    let inside = |x: usize, y: usize| rects.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]);
    let w = after_add.width;
    let outside = (0..after_add.data.len()).filter(|i| !inside(i % w, i / w)).filter(|i| after_add.data[*i] != before.data[*i]).count();
    assert_eq!(outside, 0, "pixels outside dirty rects changed");
    assert!(after_add.data != before.data, "stroke must change pixels");

    // 2. Erase part of the stroke
    let erase = brush_stroke(0.57, 0.55, 0.62, 0.57, 0.02, true);
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(erase);
    }
    let (n, _) = v.render(&s, "erase brush stroke");
    assert!(n > 0 && n * 4 < all, "erase stroke rendered {n} of {all} tiles");

    // 3. Undo the erase stroke
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.pop();
    }
    let (n, after_undo) = v.render(&s, "undo erase stroke");
    assert!(n > 0 && n * 4 < all, "undo stroke rendered {n} of {all} tiles");
    assert_eq!(after_undo.data, after_add.data);

    // 4. Add a brand-new brush mask at the end, then undo it
    s.masks.push(Mask {
        id: 6,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![brush_stroke(0.25, 0.72, 0.35, 0.75, 0.02, false)] },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -0.7, ..Default::default() },
        ..Default::default()
    });
    let (n, _) = v.render(&s, "new brush mask");
    assert!(n > 0 && n * 4 < all, "new brush mask rendered {n} of {all} tiles");
    s.masks.pop();
    let (n, _) = v.render(&s, "undo new brush mask");
    assert!(n > 0 && n * 4 < all, "undo new brush mask rendered {n} of {all} tiles");

    // 5. Zoomed window: stroke inside finishes a fraction of the window; stroke outside finishes 0 tiles.
    let mut zw = View::new(2400, 1600, 2400);
    zw.req.window = Some(lightcraft_pipeline::PixelWindow { x: 400, y: 300, w: 1600, h: 1000 });
    let (wfirst, _) = zw.render(&s, "window first");
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(brush_stroke(0.48, 0.48, 0.54, 0.50, 0.012, false));
    }
    let (n, _) = zw.render(&s, "window stroke inside");
    assert!(n > 0 && n * 4 < wfirst, "window stroke inside rendered {n} of {wfirst} tiles");
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(brush_stroke(0.02, 0.02, 0.04, 0.03, 0.008, false));
    }
    let (n, _) = zw.render(&s, "window stroke outside");
    assert_eq!(n, 0, "stroke outside zoomed window should finish 0 tiles");
}

/// Issue #416: Refine Edges expands the dirty tiles by its guided-filter reach, Decontaminate falls
/// back to a whole render, moved gradients and multi-component / inverted brush masks redo only
/// their dirty tiles — and every result matches a whole render pixel for pixel (`max == 0`).
#[test]
fn refine_edges_decontam_and_moved_gradients_match_whole_render() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1920, 1280, 1920);
    let mut s = DevelopSettings::default();
    // 1. Brush with Refine Edges = 15 (partial)
    s.masks.push(Mask {
        id: 1,
        refine: 15.0,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![brush_stroke(0.2, 0.2, 0.25, 0.2, 0.015, false)] },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.8, ..Default::default() },
        ..Default::default()
    });
    let (first, _) = v.render(&s, "refine first");
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(brush_stroke(0.75, 0.75, 0.80, 0.76, 0.015, false));
    }
    let (n, _) = v.render(&s, "refine add stroke");
    assert!(n > 0 && n < first, "refine=15 should stay partial: {n} of {first}");

    // 2. Inverted multi-component mask (Linear + Brush)
    s.masks[0].refine = 0.0;
    s.masks[0].invert = true;
    s.masks[0].components.insert(
        0,
        MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 0.4) },
        },
    );
    v.render(&s, "inverted multi first");
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[1].shape {
        strokes.push(brush_stroke(0.45, 0.55, 0.52, 0.56, 0.02, false));
    }
    let (n, _) = v.render(&s, "inverted multi stroke");
    assert!(n > 0 && n * 3 < first, "inverted multi rendered {n} of {first} tiles");

    // 3. Moved radial and linear gradients
    s.masks = vec![
        Mask {
            id: 10,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(0.3, 0.5), rx: 0.08, ry: 0.08, angle: 15.0, feather: 50.0, invert: false },
            }],
            adjust: lightcraft_develop::LocalAdjustments { exposure: 0.7, ..Default::default() },
            ..Default::default()
        },
        Mask {
            id: 11,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.5, 0.15), end: Point::new(0.5, 0.30) },
            }],
            adjust: lightcraft_develop::LocalAdjustments { exposure: -0.5, ..Default::default() },
            ..Default::default()
        },
    ];
    v.render(&s, "gradients first");
    s.masks[0].components[0].shape =
        MaskShape::Radial { center: Point::new(0.36, 0.52), rx: 0.08, ry: 0.08, angle: 15.0, feather: 50.0, invert: false };
    let (n, _) = v.render(&s, "move radial");
    assert!(n > 0 && n * 3 < first, "move radial rendered {n} of {first} tiles");
    s.masks[1].components[0].shape = MaskShape::Linear { start: Point::new(0.5, 0.20), end: Point::new(0.5, 0.35) };
    let (n, _) = v.render(&s, "move linear");
    assert!(n > 0 && n * 2 < first, "move linear rendered {n} of {first} tiles");

    // 4. Decontaminated mask falls back cleanly to a whole render.
    s.masks = vec![Mask {
        id: 20,
        decontaminate: 50.0,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![brush_stroke(0.2, 0.3, 0.3, 0.3, 0.03, false)] },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 0.8, ..Default::default() },
        ..Default::default()
    }];
    v.render(&s, "decontam first");
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(brush_stroke(0.6, 0.6, 0.7, 0.6, 0.03, false));
    }
    let (n, _) = v.render(&s, "decontam stroke");
    assert_eq!(n, first, "decontaminated mask falls back to whole render");
}

/// Issue #416: a read-only shared render (`Slot::BrushFull` borrowing `Slot::Main`'s stages)
/// matches a whole render bit for bit, adds zero stage bytes, and leaves `Main`'s last render
/// intact for the next dirty brush stroke.
#[test]
fn shared_readonly_render_keeps_zero_extra_stages_and_preserves_last() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1600, 1067, 1600);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    s.masks = vec![Mask {
        id: 1,
        components: vec![MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![brush_stroke(0.2, 0.25, 0.3, 0.28, 0.025, false)] },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 1.0, ..Default::default() },
        ..Default::default()
    }];
    let (all, _) = v.render(&s, "main initial");
    let bytes_before = lightcraft_gpu::stage_bytes(&v.cache);

    // Paint target (invert: true, strokes: []) and erase target (strokes: []) via read-only borrow.
    for (label, invert) in [("brush full paint", true), ("brush full erase", false)] {
        let mut target = s.clone();
        target.masks[0].components[0] = MaskComponent { name: None, op: MaskOp::Add, invert, shape: MaskShape::Brush { strokes: Vec::new() } };
        let (got, _) = lightcraft_gpu::try_render_shared(&v.src, &v.info, &target, &v.req, Some(&v.cache), None).expect("shared gpu");
        let fresh = lightcraft_gpu::render(&v.src, &v.info, &target, &v.req, None).expect("fresh gpu");
        assert_eq!(got.image.data, fresh.image.data, "{label}: differs from fresh render");
        assert_eq!(lightcraft_gpu::stage_bytes(&v.cache), bytes_before, "{label}: mutated shared stage cache");
    }

    // Next committed stroke on Main still starts from Main's kept last render (partial tiles).
    if let MaskShape::Brush { strokes } = &mut s.masks[0].components[0].shape {
        strokes.push(brush_stroke(0.6, 0.6, 0.7, 0.62, 0.025, false));
    }
    let (n, _) = v.render(&s, "main stroke after shared target");
    assert!(n > 0 && n * 4 < all, "stroke after BrushFull rendered {n} of {all} tiles");
}

fn brush_mask(id: u32, stroke: lightcraft_develop::BrushStroke, adjust: lightcraft_develop::LocalAdjustments) -> Mask {
    Mask {
        id,
        components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes: vec![stroke] } }],
        adjust,
        ..Default::default()
    }
}

/// Issue #416: a slider tick on a brush mask finishes only the tiles its strokes cover, with a whole render's pixels.
#[test]
fn a_brush_masks_slider_renders_only_its_strokes_tiles() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1600, 1067, 1600);
    let mut s = DevelopSettings::default();
    planes(&mut s);
    let adjust = lightcraft_develop::LocalAdjustments { exposure: 0.8, clarity: 20.0, ..Default::default() };
    s.masks.push(brush_mask(7, brush_stroke(0.3, 0.3, 0.4, 0.33, 0.025, false), adjust));
    let (all, _) = v.render(&s, "first render");
    if let Some(m) = s.masks.last_mut() {
        m.adjust.exposure = 1.1;
    }
    let (n, _) = v.render(&s, "brush mask exposure tick");
    assert!(n > 0 && n * 4 < all, "slider tick rendered {n} of {all} tiles");
}

/// Issue #416: a brush mask's Highlights or Shadows switches the tone base on, which global Clarity then weighs by
/// across the whole frame: painting such a mask, moving its Shadows to 0 and back, and undoing it each give a whole
/// render's pixels.
#[test]
fn a_mask_that_switches_the_tone_base_matches_a_whole_render() {
    if !gpu() {
        return;
    }
    let mut v = View::new(1600, 1067, 1600);
    let mut s = DevelopSettings::default();
    s.effects.clarity = 40.0;
    s.masks.push(brush_mask(
        1,
        brush_stroke(0.2, 0.2, 0.3, 0.22, 0.02, false),
        lightcraft_develop::LocalAdjustments { exposure: 0.6, ..Default::default() },
    ));
    v.render(&s, "first render");
    let shadows = lightcraft_develop::LocalAdjustments { shadows: 40.0, ..Default::default() };
    s.masks.push(brush_mask(2, brush_stroke(0.6, 0.6, 0.7, 0.62, 0.02, false), shadows));
    v.render(&s, "paint a brush mask with Shadows");
    for (shadows, what) in [(0.0, "its Shadows to 0"), (55.0, "its Shadows back on"), (30.0, "its Shadows moved")] {
        if let Some(m) = s.masks.last_mut() {
            m.adjust.shadows = shadows;
        }
        v.render(&s, what);
    }
    s.masks.pop();
    v.render(&s, "undo the brush mask");
}
