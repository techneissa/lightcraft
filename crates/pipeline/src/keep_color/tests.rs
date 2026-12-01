use super::*;
use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
use lightcraft_color::transfer::decode_srgb8;
use lightcraft_color::{REC2020, SRGB};
use lightcraft_develop::{BwMix, DevelopSettings, KeepColor, SwapArea, keep_color::TINT_SEPIA};
use lightcraft_geom::Point;
use lightcraft_raster::Rgb32f;

use crate::{Overlay, RenderRequest, SourceInfo, render};

fn px_lch(px: [u8; 4]) -> [f32; 3] {
    let lin = [decode_srgb8(px[0]), decode_srgb8(px[1]), decode_srgb8(px[2])];
    let to_2020 = SRGB.to_space(&REC2020).to_f32();
    let d: [f32; 3] = std::array::from_fn(|r| to_2020[r][0] * lin[0] + to_2020[r][1] * lin[1] + to_2020[r][2] * lin[2]);
    lab_to_lch(oklab_from_2020(d))
}

fn srgb_of(px: [u8; 4]) -> [f64; 3] {
    [f64::from(px[0]) / 255.0, f64::from(px[1]) / 255.0, f64::from(px[2]) / 255.0]
}

fn with_keep(keep_color: KeepColor) -> DevelopSettings {
    DevelopSettings { keep_color, ..Default::default() }
}

/// Issue #492: on a synthetic photo with a red patch and a blue patch, picking red keeps red's colour and makes blue
/// grey; with an oval over one of two red patches, only that one keeps its colour.
#[test]
fn picking_red_keeps_red_makes_blue_grey_and_oval_limits_to_one_red() {
    let (w, h) = (120usize, 60usize);
    let red = [0.55f32, 0.06, 0.05];
    let blue = [0.05f32, 0.10, 0.50];
    // Left third: red 1; middle third: blue; right third: red 2
    let src = Rgb32f::from_fn(w, h, |x, _| if !(40..80).contains(&x) { red } else { blue });
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let plain = render(&src, &info, &DevelopSettings::default(), &req).image;
    let red_srgb = srgb_of(plain.data[30 * w + 20]);

    let mut s = with_keep(KeepColor { colors: vec![red_srgb], ..Default::default() });
    let out = render(&src, &info, &s, &req).image;
    let (r1, b, r2) = (out.data[30 * w + 20], out.data[30 * w + 60], out.data[30 * w + 100]);
    assert!(r1[0] > r1[2] + 80, "red 1 keeps its colour: {r1:?}");
    assert!(r2[0] > r2[2] + 80, "red 2 keeps its colour on whole photo: {r2:?}");
    assert!(b[0].abs_diff(b[1]) <= 2 && b[1].abs_diff(b[2]) <= 2, "blue turns grey: {b:?}");

    // Oval over the left red patch only
    s.keep_color.area = Some(SwapArea { center: Point::new(0.16, 0.5), rx: 0.14, ry: 0.35, angle: 0.0, feather: 20.0, invert: false });
    let area_out = render(&src, &info, &s, &req).image;
    let (ar1, ab, ar2) = (area_out.data[30 * w + 20], area_out.data[30 * w + 60], area_out.data[30 * w + 100]);
    assert!(ar1[0] > ar1[2] + 80, "red inside oval stays red: {ar1:?}");
    assert!(ab[0].abs_diff(ab[2]) <= 2, "blue stays grey: {ab:?}");
    assert!(ar2[0].abs_diff(ar2[1]) <= 2 && ar2[1].abs_diff(ar2[2]) <= 2, "red outside oval turns grey: {ar2:?}");

    // ⌥ view shows only what is kept (inside oval) in colour, dimming and draining outside
    let v_req = RenderRequest { overlay: Overlay::KeepColorRange, ..req };
    let view = render(&src, &info, &s, &v_req).image;
    let (vr1, vr2) = (view.data[30 * w + 20], view.data[30 * w + 100]);
    assert!(vr1[0] > vr1[2] + 80, "inside oval kept in colour in ⌥ view: {vr1:?}");
    assert!(vr2[0].abs_diff(vr2[2]) <= 3 && vr2[0] < ar2[0], "outside oval dimmed & grey in ⌥ view: {vr2:?} vs {ar2:?}");
}

/// Invert swaps the oval's inside and outside: the colour is kept outside it and the inside goes black and white.
#[test]
fn an_inverted_oval_keeps_colour_outside_and_greys_inside() {
    let (w, h) = (120usize, 60usize);
    let red = [0.55f32, 0.06, 0.05];
    let src = Rgb32f::from_fn(w, h, |_, _| red);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let plain = render(&src, &info, &DevelopSettings::default(), &req).image;
    let area = SwapArea { center: Point::new(0.16, 0.5), rx: 0.14, ry: 0.35, angle: 0.0, feather: 20.0, invert: false };
    let at = |invert| {
        let s =
            with_keep(KeepColor { colors: vec![srgb_of(plain.data[30 * w + 20])], area: Some(SwapArea { invert, ..area }), ..Default::default() });
        let out = render(&src, &info, &s, &req).image;
        (out.data[30 * w + 20], out.data[30 * w + 100])
    };
    let (inside, outside) = at(false);
    assert!(inside[0] > inside[2] + 80, "oval: red inside keeps its colour: {inside:?}");
    assert!(outside[0].abs_diff(outside[2]) <= 2, "oval: red outside turns grey: {outside:?}");
    let (inside, outside) = at(true);
    assert!(inside[0].abs_diff(inside[2]) <= 2, "inverted: red inside turns grey: {inside:?}");
    assert!(outside[0] > outside[2] + 80, "inverted: red outside keeps its colour: {outside:?}");
}

/// B&W mix, Tint, Amount, Boost, multiple colours, and section eye off all behave as specified.
#[test]
fn bw_mix_tint_amount_boost_multi_color_and_eye_off() {
    let (w, h) = (90usize, 30usize);
    let red = [0.45f32, 0.08, 0.07];
    let blue = [0.05f32, 0.12, 0.50];
    let green = [0.06f32, 0.40, 0.08];
    let src = Rgb32f::from_fn(w, h, |x, _| {
        if x < 30 {
            red
        } else if x < 60 {
            blue
        } else {
            green
        }
    });
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let plain = render(&src, &info, &DevelopSettings::default(), &req).image;
    let red_srgb = srgb_of(plain.data[15 * w + 15]);
    let green_srgb = srgb_of(plain.data[15 * w + 75]);

    // B&W mix changes blue's grey brightness without moving kept red
    let dark_blue = with_keep(KeepColor { colors: vec![red_srgb], bw_mix: BwMix { blue: -80.0, ..Default::default() }, ..Default::default() });
    let light_blue = with_keep(KeepColor { colors: vec![red_srgb], bw_mix: BwMix { blue: 80.0, ..Default::default() }, ..Default::default() });
    let db = render(&src, &info, &dark_blue, &req).image;
    let lb = render(&src, &info, &light_blue, &req).image;
    assert!(
        lb.data[15 * w + 45][0] > db.data[15 * w + 45][0] + 25,
        "B&W mix brightens blue grey: {:?} vs {:?}",
        lb.data[15 * w + 45],
        db.data[15 * w + 45]
    );
    assert_eq!(lb.data[15 * w + 15], db.data[15 * w + 15], "kept red unaffected by B&W mix");

    // Sepia tint warms the desaturated blue patch without moving kept red
    let tinted = with_keep(KeepColor { colors: vec![red_srgb], tint_color: Some(TINT_SEPIA), tint_amount: 100.0, ..Default::default() });
    let ti = render(&src, &info, &tinted, &req).image;
    let tb = ti.data[15 * w + 45];
    assert!(tb[0] > tb[2] + 10, "sepia tint warms the grey blue patch: {tb:?}");

    // Amount 50 keeps partial colour in blue
    let half = with_keep(KeepColor { colors: vec![red_srgb], amount: 50.0, ..Default::default() });
    let hi = render(&src, &info, &half, &req).image;
    let blue_c_plain = px_lch(plain.data[15 * w + 45])[1];
    let blue_c_half = px_lch(hi.data[15 * w + 45])[1];
    assert!(blue_c_half > 0.02 && blue_c_half < blue_c_plain * 0.75, "Amount 50 keeps partial colour: {blue_c_half} vs {blue_c_plain}");

    // Boost raises saturation of kept red only, not the desaturated blue
    let base_s = with_keep(KeepColor { colors: vec![red_srgb], ..Default::default() });
    let mut boost_s = base_s.clone();
    boost_s.keep_color.boost = 80.0;
    let bi0 = render(&src, &info, &base_s, &req).image;
    let bi1 = render(&src, &info, &boost_s, &req).image;
    assert!(px_lch(bi1.data[15 * w + 15])[1] > px_lch(bi0.data[15 * w + 15])[1] + 0.015, "Boost raises kept red chroma");
    assert_eq!(bi1.data[15 * w + 45], bi0.data[15 * w + 45], "Boost leaves desaturated blue untouched");

    // Multiple colours: keep both red and green, turn blue grey
    let mut multi = with_keep(KeepColor { colors: vec![red_srgb, green_srgb], ..Default::default() });
    let mi = render(&src, &info, &multi, &req).image;
    assert!(mi.data[15 * w + 15][0] > mi.data[15 * w + 15][2] + 60, "red kept");
    assert!(mi.data[15 * w + 75][1] > mi.data[15 * w + 75][0] + 60, "green kept");
    assert!(mi.data[15 * w + 45][0].abs_diff(mi.data[15 * w + 45][2]) <= 2, "blue grey");

    // Section eye off restores plain photo bit-for-bit
    multi.set_section_enabled(SECTION, false);
    assert_eq!(render(&src, &info, &multi, &req).image, plain);
}
