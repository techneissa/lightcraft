//! The brush stroke being painted, drawn on the photo while the button is held (issue #517).
//!
//! The committed stroke is rasterized by the pipeline ([`lightcraft_pipeline::masks::brush_dabs`]
//! and friends): dabs a quarter radius apart along the path, each with a hard core and a smooth
//! feather, flow accumulating up to density. The live stroke places and paints its dabs with the
//! same functions, at screen resolution, so letting go of the button doesn't change what's
//! covered. It's incremental: each frame stamps only the dabs of the samples added since the last
//! one and uploads only the rectangle they touched. Its two textures (the coverage and the blend)
//! are kept from one stroke to the next ([`kept_texture`]).

use composite::PxRect;
use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, pos2};
use feather::FeatherTiles;
use lightcraft_geom::Point;
use lightcraft_pipeline::masks::{
    AutoRefs, accumulate, dab_alpha, dab_sample, feather_dab, median_radius, pressure_flow, pressure_radius, push_dabs_counted, push_pressures,
    search_reach, stroke_coverage, travel_flow,
};

mod fork;
use fork::feather;
pub use fork::{AutoCtx, HOLD_SECS, LiveImages, Look, TintOver, hold, paint_held};
use fork::{BlendTex, grow, kept_texture};
pub use fork::{auto, composite, target};

/// The largest live-stroke buffer edge (pixels); a bigger canvas is painted at a lower resolution.
const MAX_SIDE: usize = 4096;

/// What a stroke is painted with; a change (a new canvas size, zoom, brush) repaints it from its
/// first sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveParams {
    /// The area the stroke may cover (screen points): the canvas.
    pub clip: Rect,
    /// Buffer pixels per screen point.
    pub scale: f32,
    /// Brush radius (screen points) and its hard core (no feather), as the pipeline computes them.
    pub r: f32,
    pub hard: f32,
    /// Flow and density, 0..1.
    pub flow: f32,
    pub density: f32,
    /// Flow is coverage per brush radius travelled (process V15, `masks::flow_per_radius`), as the
    /// committed stroke paints it.
    pub per_radius: bool,
    /// The stroke's edge is feathered as one dab's is (process V16, `masks::stroke_feather`), as
    /// the committed stroke paints it.
    pub by_stroke: bool,
    /// Overlay colour and its opacity (0..1) at full coverage.
    pub color: [u8; 3],
    pub opacity: f32,
}

/// An in-progress stroke's coverage at screen resolution and the texture showing it.
pub struct LiveStroke {
    params: LiveParams,
    w: usize,
    h: usize,
    /// Coverage per buffer pixel; empty under `by_stroke`, whose coverage comes from `feather`.
    alpha: Vec<f32>,
    /// Under `by_stroke`, the Flow build-up and the edge (`masks::feather_dab`), only where painted.
    feather: FeatherTiles,
    /// Samples stamped so far, and the last one (buffer pixels).
    placed: usize,
    /// Total dabs emitted across every stamp, including the first sample.
    emitted: usize,
    last: Option<Point>,
    /// The pen pressure of the last stamped sample.
    last_pressure: f32,
    /// Auto Mask: the references of the dabs stamped so far, as the committed stroke makes them.
    refs: AutoRefs,
    /// The last dab painted (buffer pixels): how far the next one travelled.
    last_dab: Option<Point>,
    /// Buffer pixels painted since the last upload: (x0, y0, x1, y1), exclusive ends.
    dirty: Option<(usize, usize, usize, usize)>,
    texture: Option<TextureHandle>,
    /// Buffer pixels painted since the blend last caught up, and everything painted so far.
    blend_dirty: Option<PxRect>,
    painted: Option<PxRect>,
    blend: Option<BlendTex>,
    /// The loupe render this stroke was committed over, once the button is up: the blend stays
    /// drawn until that render is replaced (no flash of the unadjusted photo while the committed
    /// stroke renders) or [`HOLD_SECS`] pass.
    pub held: Option<(u64, f64)>,
    /// UI-thread milliseconds the last frame spent stamping, blending and uploading.
    last_ms: f64,
}

impl LiveStroke {
    fn new(params: LiveParams) -> LiveStroke {
        let scale = buffer_scale(params.clip, params.scale);
        let params = LiveParams { scale, ..params };
        let (w, h) = buffer_size(params.clip, scale);
        LiveStroke {
            params,
            w,
            h,
            alpha: if params.by_stroke { Vec::new() } else { vec![0.0; w * h] },
            feather: if params.by_stroke { FeatherTiles::new(w, h) } else { FeatherTiles::default() },
            placed: 0,
            emitted: 0,
            last: None,
            last_pressure: 1.0,
            refs: AutoRefs::default(),
            last_dab: None,
            dirty: None,
            texture: None,
            blend_dirty: None,
            painted: None,
            blend: None,
            held: None,
            last_ms: 0.0,
        }
    }

    /// Stroke coverage (0..1) at buffer pixel `(x, y)`; 0 outside.
    pub fn coverage(&self, x: usize, y: usize) -> f32 {
        if x >= self.w || y >= self.h {
            return 0.0;
        }
        if self.params.by_stroke {
            return self.feather.get(x, y).map_or(0.0, |[b, e]| stroke_coverage(b, e, self.params.density));
        }
        y.checked_mul(self.w).and_then(|i| i.checked_add(x)).and_then(|i| self.alpha.get(i)).copied().unwrap_or(0.0)
    }

    /// Buffer size (pixels) and pixels per screen point.
    pub fn size(&self) -> ([usize; 2], f32) {
        ([self.w, self.h], self.params.scale)
    }

    /// Stamp the dabs of `points` (screen positions of the stroke's samples so far) not yet
    /// painted, at the pen pressures `pressure` (one per point; empty: full pressure), as the
    /// pipeline scales them. Returns `true` when anything new was painted.
    pub fn stamp(&mut self, points: &[Pos2], pressure: &[f32]) -> bool {
        self.stamp_with(points, pressure, None)
    }

    /// [`Self::stamp`] with Auto Mask: each pixel takes a dab's paint by how close its colour in
    /// `auto`'s picture is to the dab's reference (`lightcraft_pipeline::masks::AutoRefs`).
    pub fn stamp_with(&mut self, points: &[Pos2], pressure: &[f32], auto: Option<AutoCtx>) -> bool {
        let Some(new) = points.get(self.placed..) else { return false };
        if new.is_empty() {
            return false;
        }
        let LiveParams { clip, scale, r, hard, flow, density, per_radius, by_stroke, .. } = self.params;
        let (r, hard) = ((r * scale) as f64, (hard * scale) as f64);
        let mut dabs = Vec::new();
        let mut pressures = Vec::new();
        let first = self.placed;
        for (k, q) in new.iter().enumerate() {
            let q = Point::new(((q.x - clip.left()) * scale) as f64, ((q.y - clip.top()) * scale) as f64);
            let before = dabs.len();
            if push_dabs_counted(&mut dabs, &mut self.emitted, self.last, q, r) {
                let pq = pressure.get(first + k).or(pressure.last()).copied().unwrap_or(1.0);
                let from = if self.last.is_some() { self.last_pressure } else { pq };
                push_pressures(&mut pressures, dabs.len() - before, from, pq);
                self.last = Some(q);
                self.last_pressure = pq;
            }
        }
        self.placed = points.len();
        let base = (r, hard);
        // buffer pixel → fraction of the guide's picture
        let to_frac = |b: f64, lo: f32, origin: f32, extent: f32| ((b as f32 / scale + lo) - origin) / extent.max(1e-6);
        // the median's radius at the scale of the guide's picture
        let rho = auto.as_ref().map_or(1, |a| median_radius(f64::from(a.long * a.guide.size()[0] as f32 / a.img_rect.width().max(1e-6))));
        for (d, p) in dabs.into_iter().zip(pressures) {
            if !(d.x.is_finite() && d.y.is_finite()) {
                continue;
            }
            let r = pressure_radius(base.0, p);
            let hard = if base.0 > 0.0 { base.1 * r / base.0 } else { base.1 };
            let flow = pressure_flow(flow, p);
            let reference = auto.as_ref().map(|a| {
                let (gx, gy) = a.guide.pixel(
                    to_frac(d.x, clip.left(), a.img_rect.left(), a.img_rect.width()),
                    to_frac(d.y, clip.top(), a.img_rect.top(), a.img_rect.height()),
                );
                // (the dab's radius in the picture's pixels)
                let rg = r / f64::from(scale) * a.guide.size()[0] as f64 / f64::from(a.img_rect.width().max(1e-6));
                self.refs.next(dab_sample(|x, y| a.guide.median(x, y, rho), gx, gy, search_reach(rg)))
            });
            // the first dab counts one radius, as the committed stroke's does
            let travelled = self.last_dab.map_or(r, |a| a.dist(d));
            self.last_dab = Some(d);
            let flow = if per_radius { travel_flow(flow, travelled, r) } else { flow };
            let x0 = (d.x - r).floor().clamp(0.0, self.w as f64) as usize;
            let x1 = (d.x + r).ceil().clamp(0.0, self.w as f64) as usize;
            let y0 = (d.y - r).floor().clamp(0.0, self.h as f64) as usize;
            let y1 = (d.y + r).ceil().clamp(0.0, self.h as f64) as usize;
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                for x in x0..x1 {
                    let dd = Point::new(x as f64 + 0.5, y as f64 + 0.5).dist(d);
                    if dd > r {
                        continue;
                    }
                    let mut a = dab_alpha(dd, r, hard);
                    if let (Some(ctx), Some(rf)) = (auto.as_ref(), reference) {
                        let (gx, gy) = ctx.guide.pixel(
                            to_frac(x as f64 + 0.5, clip.left(), ctx.img_rect.left(), ctx.img_rect.width()),
                            to_frac(y as f64 + 0.5, clip.top(), ctx.img_rect.top(), ctx.img_rect.height()),
                        );
                        a *= rf.weight(ctx.guide.median(gx, gy, rho));
                    }
                    if by_stroke {
                        // (a dab with no Flow paints nothing: no tile is made for it)
                        if let Some([b, e]) = (flow > 0.0).then(|| self.feather.get_mut(x, y)).flatten() {
                            feather_dab(b, e, a, flow);
                        }
                    } else if let Some(v) = self.alpha.get_mut(y * self.w + x) {
                        *v = accumulate(*v, a, flow, density);
                    }
                }
            }
            grow(&mut self.dirty, (x0, y0, x1, y1));
            grow(&mut self.blend_dirty, (x0, y0, x1, y1));
            grow(&mut self.painted, (x0, y0, x1, y1));
        }
        true
    }

    /// The overlay colour of coverage `a`.
    fn pixel(&self, a: f32) -> Color32 {
        let [r, g, b] = self.params.color;
        let alpha = (a * self.params.opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    fn region(&self, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> ColorImage {
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            for x in x0..x1 {
                px.push(self.pixel(self.coverage(x, y)));
            }
        }
        ColorImage::new([x1 - x0, y1 - y0], px)
    }

    /// Bring the texture up to date (the whole buffer the first time, then only what changed).
    fn upload(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        match (&mut self.texture, self.dirty.take()) {
            (None, _) => {
                let image = self.region((0, 0, self.w, self.h));
                self.texture = Some(kept_texture(ctx, "brush-live-stroke", image));
            }
            (Some(_), Some(rect)) => {
                let image = self.region(rect);
                if let Some(t) = &mut self.texture {
                    t.set_partial([rect.0, rect.1], image, TextureOptions::LINEAR);
                }
            }
            (Some(_), None) => {}
        }
        self.texture.as_ref()
    }
}

/// Pixels per screen point of a buffer covering `clip`: `want`, lowered so no edge exceeds
/// [`MAX_SIDE`].
fn buffer_scale(clip: Rect, want: f32) -> f32 {
    let want = if want.is_finite() && want > 0.0 { want } else { 1.0 };
    let long = clip.width().max(clip.height());
    if long.is_finite() && long * want > MAX_SIDE as f32 { MAX_SIDE as f32 / long } else { want }
}

fn buffer_size(clip: Rect, scale: f32) -> (usize, usize) {
    let side = |v: f32| {
        let v = (v * scale).ceil();
        if v.is_finite() { (v.max(1.0) as usize).min(MAX_SIDE) } else { 1 }
    };
    (side(clip.width()), side(clip.height()))
}

/// Paint the live stroke whose samples so far are `points` (screen positions) into `painter`,
/// keeping its buffer in `slot` (a new stroke, or new parameters, start it afresh). With
/// `look.images` the stroke shows the adjustment under the brush, not only its coverage colour.
pub fn paint(
    slot: &mut Option<LiveStroke>,
    ctx: &egui::Context,
    painter: &egui::Painter,
    params: LiveParams,
    points: &[Pos2],
    pressure: &[f32],
    look: &Look,
) {
    let fresh = match slot {
        Some(s) => {
            // the same stroke when painted with the same parameters (at the scale it settled on)
            let same = s.params == LiveParams { scale: buffer_scale(params.clip, params.scale), ..params };
            !same || points.len() < s.placed || s.held.is_some()
        }
        None => true,
    };
    if fresh {
        *slot = Some(LiveStroke::new(params));
    }
    let Some(s) = slot else { return };
    let t0 = std::time::Instant::now();
    let guide = look.images.filter(|_| look.auto).map(|i| (auto::guide_for(i.key.0, &i.base), i.img_rect));
    let new_dabs = s.stamp_with(points, pressure, guide.as_ref().map(|(guide, img_rect)| AutoCtx { guide, img_rect: *img_rect, long: look.long }));
    let blended = look.images.is_some_and(|images| s.draw_blend(ctx, painter, images));
    if let (true, Some(over)) = (blended, &look.over) {
        over.paint(painter);
    }
    if look.overlay || (!blended && look.tint) {
        let clip = s.params.clip;
        // the buffer's pixels may overhang the canvas by a fraction of a pixel: map them exactly
        let (w, h, scale) = (s.w as f32, s.h as f32, s.params.scale);
        let rect = Rect::from_min_size(clip.min, egui::vec2(w / scale, h / scale));
        if let Some(t) = s.upload(ctx) {
            painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
    // (a frame with nothing new to paint says nothing about the cost of painting)
    if new_dabs {
        s.last_ms = t0.elapsed().as_secs_f64() * 1e3;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    mod fork;

    fn params() -> LiveParams {
        LiveParams {
            clip: Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0)),
            scale: 1.0,
            r: 10.0,
            hard: 5.0,
            flow: 1.0,
            density: 1.0,
            per_radius: true,
            by_stroke: false,
            color: [230, 30, 40],
            opacity: 0.5,
        }
    }

    /// Issue #517: two samples far apart (a fast stroke) paint a continuous band between them,
    /// Process V15: the live stroke adds Flow per brush radius travelled, as the committed one does,
    /// so a slow drag (a sample every point) and a fast one cover a point the same; a stroke's centre
    /// at Flow 25 is covered by 1 − 0.75² (Feather 0 here). Before V15 the slow drag built up more.
    #[test]
    fn flow_per_radius_does_not_depend_on_the_drag_speed() {
        let p = LiveParams { flow: 0.25, hard: 10.0, ..params() };
        let paint = |per_radius: bool, step: usize| {
            let mut s = LiveStroke::new(LiveParams { per_radius, ..p });
            let pts: Vec<Pos2> = (20..=380).step_by(step).map(|x| pos2(x as f32, 100.0)).collect();
            for n in 1..=pts.len() {
                s.stamp(&pts[..n], &[]);
            }
            s.coverage(200, 100)
        };
        let (fast, slow) = (paint(true, 360), paint(true, 1));
        assert!((fast - 0.4375).abs() < 0.03, "{fast}");
        assert!((fast - slow).abs() < 0.02, "fast {fast} vs slow {slow}");
        assert!(paint(false, 1) > paint(false, 360), "before V15 a slow drag builds up more");
    }

    /// not two separate dabs.
    #[test]
    fn a_fast_segment_is_painted_continuously() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(20.0, 100.0)], &[]);
        s.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        for x in 20..380 {
            assert!(s.coverage(x, 100) > 0.99, "a gap at x = {x}: {}", s.coverage(x, 100));
        }
        // the feather: full inside the core, fading to nothing at the radius
        assert!(s.coverage(200, 104) > 0.99);
        assert!((0.01..0.99).contains(&s.coverage(200, 108)), "{}", s.coverage(200, 108));
        assert_eq!(s.coverage(200, 111), 0.0);
    }

    /// Process V16 (`by_stroke`): the live stroke's edge falls off over the feather as one dab's
    /// does, as the committed stroke's does (`masks::stroke_coverage`), where accumulating every
    /// dab piles the soft edges up; stamped a frame at a time it is the same.
    #[test]
    fn by_stroke_the_live_edge_is_feathered_as_one_dab() {
        let soft = LiveParams { hard: 0.0, by_stroke: true, ..params() };
        let mut s = LiveStroke::new(soft);
        s.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        // (it holds the tiles the stroke crossed, not a plane of the whole buffer)
        assert!(s.alpha.is_empty() && s.feather.bytes() < s.w * s.h * 4, "{} bytes", s.feather.bytes());
        for dy in 0..10 {
            let want = dab_alpha(dy as f64 + 0.5, 10.0, 0.0);
            let got = s.coverage(200, 100 + dy);
            assert!((got - want).abs() < 0.02, "{dy} px off the line: {got}, one dab paints {want}");
        }
        let mut old = LiveStroke::new(LiveParams { by_stroke: false, ..soft });
        old.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        assert!(old.coverage(200, 105) > s.coverage(200, 105) + 0.2, "{} vs {}", old.coverage(200, 105), s.coverage(200, 105));
        let pts = [pos2(30.0, 40.0), pos2(200.0, 150.0), pos2(390.0, 20.0)];
        let (mut once, mut steps) = (LiveStroke::new(LiveParams { flow: 0.4, ..soft }), LiveStroke::new(LiveParams { flow: 0.4, ..soft }));
        once.stamp(&pts, &[]);
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.plane(), steps.plane());
    }

    /// Painting the samples one frame at a time gives the same coverage as all at once (what the
    /// committed stroke does).
    #[test]
    fn incremental_stamping_matches_painting_the_whole_path() {
        let pts = [pos2(30.0, 40.0), pos2(200.0, 150.0), pos2(210.0, 152.0), pos2(390.0, 20.0)];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.stamp(&pts, &[]);
        let mut steps = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.plane(), steps.plane());
    }

    /// Crossing the budget in separate frames must match one stamp, including pressure state.
    #[test]
    fn incremental_stamping_respects_the_whole_stroke_budget() {
        use lightcraft_pipeline::masks::MAX_STROKE_DABS;

        let pts = [pos2(20.0, 20.0), pos2(80.0, 20.0), pos2(200.0, 80.0), pos2(21.0, 20.0)];
        let pressure = [0.2, 0.4, 1.0, 0.9];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.emitted = MAX_STROKE_DABS - 3;
        once.stamp(&pts, &pressure);
        let mut steps = LiveStroke::new(once.params);
        steps.emitted = MAX_STROKE_DABS - 3;
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &pressure[..n]);
        }
        assert_eq!(once.plane(), steps.plane());
        assert_eq!(once.emitted, MAX_STROKE_DABS);
        assert_eq!(steps.emitted, once.emitted);
        assert_eq!(once.last, Some(Point::new(80.0, 20.0)));
        assert_eq!(steps.last, once.last);
        assert_eq!(once.last_pressure, pressure[1]);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert!(once.coverage(80, 20) > 0.0);
        assert_eq!(once.coverage(200, 80), 0.0);
        let alpha = steps.plane().clone();
        let more = [pts[0], pts[1], pts[2], pts[3], pos2(300.0, 100.0)];
        steps.stamp(&more, &[1.0; 5]);
        assert_eq!(steps.plane(), alpha, "later frames cannot paint or reconnect discarded samples");
        assert_eq!(steps.last, once.last);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert_eq!(steps.emitted, MAX_STROKE_DABS);
    }

    #[test]
    fn hostile_input_paints_nothing_and_does_not_panic() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(f32::NAN, 3.0), pos2(f32::INFINITY, -1e30), pos2(-5000.0, 9000.0)], &[]);
        assert!(s.plane().iter().all(|a| *a == 0.0));
        // an enormous canvas is painted at a capped resolution
        let big = LiveStroke::new(LiveParams { clip: Rect::from_min_size(Pos2::ZERO, vec2(1e6, 10.0)), scale: 2.0, ..params() });
        assert!(big.w <= MAX_SIDE && big.h >= 1);
    }

    /// The live stroke scales its dabs by pen pressure as the committed one does: a light touch paints a thinner,
    /// fainter line, and a pressure list shorter than the points (or hostile values) is handled.
    #[test]
    fn pen_pressure_thins_and_fades_the_live_stroke() {
        let pts = [pos2(20.0, 100.0), pos2(380.0, 100.0)];
        let mut full = LiveStroke::new(params());
        full.stamp(&pts, &[]);
        let mut light = LiveStroke::new(params());
        light.stamp(&pts, &[0.2, 0.2]);
        let rows = |s: &LiveStroke| (0..s.h).filter(|y| s.coverage(200, *y) > 0.01).count();
        assert!(rows(&light) < rows(&full), "{} vs {}", rows(&light), rows(&full));
        assert!(light.coverage(200, 100) < full.coverage(200, 100));
        let mut odd = LiveStroke::new(params());
        odd.stamp(&pts, &[f32::NAN]);
        assert!(odd.plane().iter().all(|v| v.is_finite()));
    }
}
