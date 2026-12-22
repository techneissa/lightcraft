//! The fork's modules of `brush_live` (`fork/merging.md`).

use std::sync::Arc;

use composite::{Blend, Mapping, PxRect};
use egui::{Color32, ColorImage, Rect, TextureHandle, TextureOptions, pos2};
use feather::FeatherTiles;

use super::LiveStroke;

#[path = "auto.rs"]
pub mod auto;
#[path = "composite.rs"]
pub mod composite;
#[path = "feather.rs"]
pub(super) mod feather;
#[path = "target.rs"]
pub mod target;

/// What a live stroke is blended over: the photo as it is drawn now, and as it would look with the
/// mask covering all of it ([`target`]), both at the size the photo is drawn on `img_rect`.
#[derive(Clone)]
pub struct LiveImages {
    pub base: Arc<ColorImage>,
    pub target: Arc<ColorImage>,
    /// The render keys of the two pictures (a new pair starts the blend afresh).
    pub key: (u64, u64),
    pub img_rect: Rect,
}

/// The picture an Auto Mask stroke reads while it is painted, and where it is drawn.
pub struct AutoCtx<'a> {
    pub guide: &'a auto::Guide,
    pub img_rect: Rect,
    /// Screen points per photo long edge (as the brush's radius is measured): the scale of the
    /// median pixels are compared by (`lightcraft_pipeline::masks::median_radius`).
    pub long: f32,
}

/// The blended picture and the texture showing it.
pub(super) struct BlendTex {
    pub(super) blend: Blend,
    pub(super) texture: Option<TextureHandle>,
    pub(super) key: (u64, u64),
    pub(super) rect: Rect,
    /// Picture pixels changed since the last upload.
    pub(super) dirty: Option<PxRect>,
}

/// The longest a released stroke's blend stays on screen waiting for the committed render.
pub const HOLD_SECS: f64 = 3.0;

/// The texture called `name`, now showing `image`. The egui context keeps it from stroke to stroke and an image of its size
/// is written into it: textures made per stroke piled up on the GPU while the window was covered, where egui-wgpu makes new
/// ones but holds back the freed ones (issue #379). Another size replaces its contents under the same id, freeing nothing.
pub(super) fn kept_texture(ctx: &egui::Context, name: &'static str, image: impl Into<egui::ImageData>) -> TextureHandle {
    let image = image.into();
    let id = egui::Id::unique(name);
    let Some(mut texture) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) else {
        let texture = ctx.load_texture(name, image, TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
        return texture;
    };
    if texture.size() == image.size() {
        texture.set_partial([0, 0], image, TextureOptions::LINEAR);
    } else {
        texture.set(image, TextureOptions::LINEAR);
    }
    texture
}

pub(super) fn grow(d: &mut Option<PxRect>, r: PxRect) {
    *d = Some(match *d {
        Some((a, b, c, e)) => (a.min(r.0), b.min(r.1), c.max(r.2), e.max(r.3)),
        None => r,
    });
}

/// How the live stroke is drawn this frame.
pub struct Look<'a> {
    /// The photo's pictures to blend the adjustment from (`None`: coverage colour only).
    pub images: Option<&'a LiveImages>,
    /// Draw the coverage colour over the blend too (Show Overlay).
    pub overlay: bool,
    /// The coverage colour may stand in for the blend while there is none to draw. `false` with the
    /// overlay hidden: the stroke then shows nothing of its own until the blend is ready (issue #2549).
    pub tint: bool,
    /// Auto Mask: weigh the dabs by the picture under them.
    pub auto: bool,
    /// Screen points per photo long edge (as the brush's radius is measured; Auto Mask).
    pub long: f32,
    /// Egui time (seconds), for the hold after release.
    pub now: f64,
    /// The mask overlay of the committed strokes ([`crate::mask_tint`]: the loupe's render key and the picture's rect), drawn
    /// over the blend, which would hide the one under it.
    pub over: Option<TintOver<'a>>,
}

/// The mask overlay to draw over a picture that covers the loupe's own.
#[derive(Clone, Copy)]
pub struct TintOver<'a> {
    pub tints: &'a crate::mask_tint::MaskTints,
    /// The photo and the key of the loupe render the tint belongs to.
    pub photo: lightcraft_catalog::PhotoId,
    pub key: u64,
    pub rect: Rect,
}

impl TintOver<'_> {
    pub(super) fn paint(&self, painter: &egui::Painter) {
        self.tints.paint(painter, crate::render::Slot::Main, self.photo, self.key, self.rect);
    }
}

impl LiveStroke {
    /// The picture pixels every painted buffer pixel maps to, for the picture drawn on `img_rect`.
    fn mapping(&self, img_rect: Rect, size: [usize; 2]) -> Mapping {
        Mapping { clip: self.params.clip, scale: self.params.scale, img_rect, size }
    }

    /// Bring the blended picture up to date and draw it over the photo. `false` when there is
    /// nothing to draw it from (no pictures of the same size, nothing painted yet).
    pub(super) fn draw_blend(&mut self, ctx: &egui::Context, painter: &egui::Painter, images: &LiveImages) -> bool {
        let Some(painted) = self.painted else { return false };
        let size = images.base.size;
        let map = self.mapping(images.img_rect, size);
        let stale = self.blend.as_ref().is_none_or(|b| b.key != images.key || b.rect != images.img_rect);
        if stale {
            let Some(blend) = Blend::new(images.base.clone(), images.target.clone()) else {
                self.blend = None;
                return false;
            };
            // a new pair of pictures: everything painted so far is mixed in again
            self.blend = Some(BlendTex { blend, texture: None, key: images.key, rect: images.img_rect, dirty: None });
            self.blend_dirty = Some(painted);
        }
        let Some(mut bt) = self.blend.take() else { return false };
        if let Some(d) = self.blend_dirty.take() {
            let rect = map.picture_rect(d);
            if let Some(done) = bt.blend.update(rect, |x, y| {
                let (bx, by) = map.buffer_px(x, y);
                self.coverage(bx, by)
            }) {
                grow(&mut bt.dirty, done);
            }
        }
        match (&mut bt.texture, bt.dirty.take()) {
            (None, _) => {
                // (it starts as the photo: no copy, the pixels the loupe was made from are shared)
                let mut tex = kept_texture(ctx, "brush-live-blend", images.base.clone());
                // …with what is painted so far mixed in
                if let Some(rect) = self.painted.map(|p| map.picture_rect(p)) {
                    let rect = (rect.0, rect.1, rect.2.min(size[0]), rect.3.min(size[1]));
                    if rect.0 < rect.2 && rect.1 < rect.3 {
                        tex.set_partial([rect.0, rect.1], bt.blend.region(rect), TextureOptions::LINEAR);
                    }
                }
                bt.texture = Some(tex);
            }
            (Some(t), Some(rect)) => t.set_partial([rect.0, rect.1], bt.blend.region(rect), TextureOptions::LINEAR),
            (Some(_), None) => {}
        }
        if let Some(t) = &bt.texture {
            painter.image(t.id(), images.img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        self.blend = Some(bt);
        true
    }

    /// Draw the blend of a stroke whose button is up while the committed render is on its way.
    fn draw_held(&mut self, painter: &egui::Painter, img_rect: Rect) -> bool {
        match &self.blend {
            Some(BlendTex { texture: Some(t), rect, .. }) if *rect == img_rect => {
                painter.image(t.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                true
            }
            _ => false,
        }
    }

    /// Every buffer pixel's coverage, row by row.
    #[cfg(test)]
    pub(super) fn plane(&self) -> Vec<f32> {
        (0..self.h).flat_map(|y| (0..self.w).map(move |x| (x, y))).map(|(x, y)| self.coverage(x, y)).collect()
    }

    /// The blended picture drawn under the stroke.
    #[cfg(test)]
    pub(crate) fn blend_image(&self) -> Option<&ColorImage> {
        self.blend.as_ref().map(|b| b.blend.image())
    }

    /// UI-thread milliseconds the last frame spent on this stroke, when it shows the adjustment.
    pub fn live_ms(&self) -> Option<f64> {
        self.blend.as_ref().map(|_| self.last_ms)
    }
}

/// Keep drawing the adjustment of a stroke whose button just came up, until the render with the
/// committed stroke replaces the loupe (`main_key` changes) or [`HOLD_SECS`] pass. Returns whether
/// the stroke is still held; when not, drop it.
pub fn paint_held(
    slot: &mut Option<LiveStroke>,
    painter: &egui::Painter,
    img_rect: Rect,
    main_key: Option<u64>,
    now: f64,
    (tints, photo): (&crate::mask_tint::MaskTints, lightcraft_catalog::PhotoId),
) -> bool {
    let Some(s) = slot else { return false };
    let Some((key, since)) = s.held else { return false };
    if Some(key) != main_key || now - since > HOLD_SECS || !s.draw_held(painter, img_rect) {
        *slot = None;
        return false;
    }
    TintOver { tints, photo, key, rect: img_rect }.paint(painter);
    true
}

/// The stroke was committed over the loupe render `main_key`: keep showing it (see [`paint_held`]).
pub fn hold(slot: &mut Option<LiveStroke>, main_key: Option<u64>, now: f64) {
    match (slot.as_mut(), main_key) {
        (Some(s), Some(k)) if s.blend.is_some() => {
            s.held = Some((k, now));
            // only the blended picture is drawn from now on: the coverage goes
            s.alpha = Vec::new();
            s.feather = FeatherTiles::default();
        }
        _ => *slot = None,
    }
}
