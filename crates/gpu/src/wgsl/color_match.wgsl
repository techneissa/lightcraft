// Shared OkLab colour matcher (`lightcraft_pipeline::color_match`), used by Recolor (`color_swap.wgsl`),
// Color Range masks (`mask.wgsl` kind 3) and Keep Color (`keep_color.wgsl`).

// `ColorMatch::words`: l, c, cos(h), sin(h), sat; the half-widths in hue (towards a smaller, a larger hue), saturation and
// lightness; edge; coloured; the chroma limits for a coloured reference (2) and a neutral one (2), and what they gain in
// the dark; the `hue` weight's half-widths (hue, lightness); scene.
alias MatchKey = array<f32, 19>;

// The key at parameter word `b`.
fn match_key(b: u32) -> MatchKey {
    var k: MatchKey;
    for (var i = 0u; i < MATCH_WORDS; i++) {
        k[i] = pf(b + i);
    }
    return k;
}

// `color_match::darkness`.
fn cm_darkness(l: f32) -> f32 {
    return 1.0 - sstep(CM_DARK0, CM_DARK1, l);
}

// `ColorMatch::membership` for OkLab pixel `lab`. Returns vec2(full, hue).
fn match_member(lab: vec3<f32>, k: MatchKey) -> vec2<f32> {
    let c = length(lab.yz);
    return match_member_scene(lab, vec3<f32>(c / max(lab.x, 0.05), c, ok_hue(lab.y, lab.z)), k);
}

// `ColorMatch::membership_scene`: `match_member` with the pixel's saturation, chroma for the limits and hue measured
// elsewhere.
fn match_member_scene(lab: vec3<f32>, scene: vec3<f32>, k: MatchKey) -> vec2<f32> {
    let c = length(lab.yz);
    let h = select(ok_hue(lab.y, lab.z), scene.z, k[18] > 0.5);
    let coloured = k[10];
    let turn = wrap_angle(h - ok_hue(k[2], k[3]));
    let dh_angle = abs(turn);
    let dh = dh_angle / select(k[5], k[6], turn >= 0.0) * coloured;
    let ds = (scene.x - k[4]) / k[7];
    let dl = (lab.x - k[0]) / k[8];
    let d = sqrt(dh * dh + ds * ds + dl * dl);
    let gc = c + (scene.y - c) * k[18];
    let gain = k[15] * cm_darkness(lab.x);
    let neutral = 1.0 - sstep(k[13] + gain, k[14] + gain, gc);
    let gate = neutral - coloured * (neutral - sstep(k[11] + gain, k[12] + gain, gc));
    let full = (1.0 - sstep(k[9], 1.0, d)) * gate;
    let loose = 1.0 - sstep(k[16] * 1.2, k[16] * 2.0 + 0.1, dh_angle);
    let weak = sstep(CM_WEAK0, CM_WEAK1, c) * (1.0 - sstep(CM_WEAK2, CM_WEAK3, c));
    let in_light = 1.0 - sstep(0.5, 1.0, abs((lab.x - k[0]) / k[17]));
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
