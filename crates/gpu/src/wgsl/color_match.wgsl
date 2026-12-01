// Shared OkLab colour matcher (`lightcraft_pipeline::color_match`), used by Recolor (`color_swap.wgsl`),
// Color Range masks (`mask.wgsl` kind 3) and Keep Color (`keep_color.wgsl`).

// `ColorMatch::membership` for OkLab pixel `lab` against a 9-word matcher key:
// (l, c, cos(h), sin(h), sat, wh, ws, wl, edge). Returns vec2(full, hue).
fn match_member(
    lab: vec3<f32>,
    kl: f32,
    kc: f32,
    kch: f32,
    ksh: f32,
    ksat: f32,
    wh: f32,
    ws: f32,
    wl: f32,
    edge: f32,
) -> vec2<f32> {
    return match_member_sat(lab, length(lab.yz) / max(lab.x, 0.05), kl, kc, kch, ksh, ksat, wh, ws, wl, edge);
}

// `ColorMatch::membership_sat`: `match_member` with the pixel's saturation `sat` measured elsewhere.
fn match_member_sat(
    lab: vec3<f32>,
    sat: f32,
    kl: f32,
    kc: f32,
    kch: f32,
    ksh: f32,
    ksat: f32,
    wh: f32,
    ws: f32,
    wl: f32,
    edge: f32,
) -> vec2<f32> {
    let c = length(lab.yz);
    let h = ok_hue(lab.y, lab.z);
    let coloured = sstep(CM_FROM0, CM_FROM1, kc);
    let dh_angle = abs(wrap_angle(h - ok_hue(kch, ksh)));
    let dh = dh_angle / wh * coloured;
    let ds = (sat - ksat) / ws;
    let dl = (lab.x - kl) / wl;
    let d = sqrt(dh * dh + ds * ds + dl * dl);
    let gate = 1.0 - coloured * (1.0 - sstep(CM_PIX0, CM_PIX1, c));
    let full = (1.0 - sstep(edge, 1.0, d)) * gate;
    let loose = 1.0 - sstep(wh * 1.2, wh * 2.0 + 0.1, dh_angle);
    let weak = sstep(CM_WEAK0, CM_WEAK1, c) * (1.0 - sstep(CM_WEAK2, CM_WEAK3, c));
    let in_light = 1.0 - sstep(0.5, 1.0, abs(dl));
    return vec2<f32>(full, max(full, loose * weak * coloured * in_light));
}

// `AreaK::weight` at `p` (long-edge units): radial oval falloff; 1 when `has_area == 0`, and 1 minus it when `has_area`
// is 2 (`AreaK::flag`: the oval's outside).
fn area_weight(has_area: f32, cx: f32, cy: f32, co: f32, si: f32, rx: f32, ry: f32, feather: f32, p: vec2<f32>) -> f32 {
    if (has_area == 0.0) {
        return 1.0;
    }
    let dv = p - vec2<f32>(cx, cy);
    let x = dv.x * co - dv.y * si;
    let y = dv.x * si + dv.y * co;
    let r = sqrt((x / rx) * (x / rx) + (y / ry) * (y / ry));
    let w = 1.0 - sstep(1.0 - max(feather, 0.01), 1.0, r);
    if (has_area > 1.5) {
        return 1.0 - w;
    }
    return w;
}

// `color_match::range_view` of display-linear Rec.2020 `d` at weight `w` and OkLab accent `accent_lab`.
fn range_view_color(d: vec3<f32>, w: f32, accent_lab: vec3<f32>) -> vec3<f32> {
    let lab = oklab(d);
    let dim = vec3<f32>(lab.x * CM_DIM, 0.0, 0.0);
    var o = dim + (lab - dim) * w;
    let glow = 4.0 * w * (1.0 - w) * CM_GLOW;
    let accent = vec3<f32>(clamp(accent_lab.x, 0.7, 0.95), accent_lab.y, accent_lab.z);
    o = o + (accent - o) * glow;
    return oklab_inv(o);
}
