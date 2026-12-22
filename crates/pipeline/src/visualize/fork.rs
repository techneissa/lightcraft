//! The fork's own views over a render, kept out of official's `visualize.rs`.

use super::Overlay;
use crate::for_rows;
use lightcraft_color::transfer::{decode_srgb8, encode_srgb8};
use lightcraft_color::{REC2020, SRGB};
use lightcraft_raster::{Plane, Rgba8};

/// [`Overlay::RetouchEffect`]'s glow (sRGB): a warm amber, apart from the grey photo under it and from skin.
pub const EFFECT_GLOW: [u8; 3] = [255, 172, 48];

/// [`Overlay::RetouchEffect`]: how bright the grey photo stays where nothing changes.
const EFFECT_DIM: f32 = 0.36;

/// [`Overlay::RetouchEffect`]: the photo dark and grey, mixed toward [`EFFECT_GLOW`] by the map `plane` (0…1; none:
/// nothing changes), the glow shaded by the photo's own lightness so the face stays readable under it.
pub(super) fn retouch_effect(img: &mut Rgba8, plane: Option<&Plane>) {
    let w = img.width;
    for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let v = plane.and_then(|p| p.data.get(y * w + x)).copied().unwrap_or(0.0);
            let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
            let l = (0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32) / 255.0;
            let grey = 255.0 * EFFECT_DIM * l;
            let shade = 0.45 + 0.55 * l;
            let mix = |glow: u8| (grey + (glow as f32 * shade - grey) * v).round().clamp(0.0, 255.0) as u8;
            *px = [mix(EFFECT_GLOW[0]), mix(EFFECT_GLOW[1]), mix(EFFECT_GLOW[2]), 255];
        }
    });
}

/// Draw mask alpha `a` over `img` in Recolor's range-view style ([`crate::color_match::range_view`]):
/// dimmed and drained of colour outside, full colour inside, amber glow along the fade.
pub(super) fn mask_range_view(img: &mut Rgba8, a: &Plane) {
    let to_2020 = SRGB.to_space(&REC2020).to_f32();
    let to_srgb = REC2020.to_space(&SRGB).to_f32();
    let accent = crate::recolor::srgb_to_oklab(crate::color_match::VIEW_AMBER);
    let w = img.width;
    for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let lin = [decode_srgb8(px[0]), decode_srgb8(px[1]), decode_srgb8(px[2])];
            let d = std::array::from_fn(|r| to_2020[r][0] * lin[0] + to_2020[r][1] * lin[1] + to_2020[r][2] * lin[2]);
            let out = crate::color_match::range_view(d, a.data[y * w + x], accent);
            let s: [f32; 3] = std::array::from_fn(|r| to_srgb[r][0] * out[0] + to_srgb[r][1] * out[1] + to_srgb[r][2] * out[2]);
            *px = [encode_srgb8(s[0]), encode_srgb8(s[1]), encode_srgb8(s[2]), 255];
        }
    });
}

/// Draw the photo's depth map in greys (near white, far black) with optional mask alpha `alpha`
/// tinted in `color` at `opacity` (0..100).
pub fn depth_map_view(
    img: &mut Rgba8,
    field: &lightcraft_relight::Field,
    frame: &crate::geometry::Frame,
    alpha: Option<&Plane>,
    color: [u8; 3],
    opacity: u8,
) {
    let op = opacity.min(100) as f32 / 100.0;
    let col = color.map(|c| c as f32);
    let (w, h) = (img.width, img.height);
    let map = frame.for_mask(true).out_to_mask(w, h);
    for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let n = map.apply(lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let d = field.norm_depth_at(n.x as f32, n.y as f32);
            let grey = (1.0 - d) * 255.0;
            let a = alpha.map_or(0.0, |p| p.data[y * w + x].clamp(0.0, 1.0));
            let out: [u8; 3] = std::array::from_fn(|c| (grey + (col[c] - grey) * a * op).round().clamp(0.0, 255.0) as u8);
            *px = [out[0], out[1], out[2], 255];
        }
    });
}

impl Overlay {
    /// [`Overlay::RetouchEffect`]'s `face` for every face.
    pub const ALL_FACES: u8 = u8::MAX;
}
