// Recolor (fork, issue #460): `lightcraft_pipeline::color_swap`, step by step. An entry's words are in the parameter
// block from `b` (`SwapK::words`): the matcher's key (`ColorMatch::words`), then from `SW_TO` on the To colour in OkLab;
// Intensity; Keep Lightness; how neutral the To colour is; whether it has an area, then the area: centre, cosine and
// sine, semi-axes, feather (`AreaK`, issue #481).
const SW_TO: u32 = MATCH_WORDS;

// `AreaK::weight` at `p` (long-edge units): the radial mask's falloff (`masks::radial_falloff`); 1 with no area.
fn swap_area(b: u32, p: vec2<f32>) -> f32 {
    let a = b + SW_TO + 6u;
    return area_weight(pf(a), pf(a + 1u), pf(a + 2u), pf(a + 3u), pf(a + 4u), pf(a + 5u), pf(a + 6u), pf(a + 7u), p);
}

// `SwapK::membership` for a pixel of OkLab `lab`: the weight of the whole change and of a change of hue alone.
fn swap_member(b: u32, lab: vec3<f32>, p: vec2<f32>) -> vec2<f32> {
    let a = swap_area(b, p);
    if (a <= 0.0) {
        return vec2<f32>(0.0);
    }
    return match_member(lab, match_key(b)) * a;
}

// `SwapK::apply` (`recolor::shade` with this membership).
fn swap_one(b: u32, lab: vec3<f32>, p: vec2<f32>) -> vec3<f32> {
    let k0 = min(pf(b + SW_TO + 3u), 1.0);
    if (k0 <= 0.0) {
        return lab;
    }
    let member = swap_member(b, lab, p);
    if (member.y <= 0.0) {
        return lab;
    }
    let k = k0 * member.x;
    let k_hue = k0 * max(member.y - member.x, 0.0);
    if (k <= 0.0 && k_hue <= 0.0) {
        return lab;
    }
    let rl = pf(b);
    let rc = pf(b + 1u);
    let hr = ok_hue(pf(b + 2u), pf(b + 3u));
    let c = length(lab.yz);
    let h = ok_hue(lab.y, lab.z);
    let tl = vec3<f32>(pf(b + SW_TO), pf(b + SW_TO + 1u), pf(b + SW_TO + 2u));
    let lt = tl.x;
    let ct = length(tl.yz);
    let ht = ok_hue(tl.y, tl.z);
    var l1 = lab.x;
    if (pf(b + SW_TO + 4u) == 0.0) {
        l1 = recolor_lightness(lab.x, rl, lt);
    }
    let coloured = rc_smooth(RC_GREY0, RC_GREY1, rc);
    let grey = select(1.0, clamp(l1 / lt, 0.0, 1.0), lt > 1e-6) * (1.0 - rc_smooth(lt, max(lt, 0.95) + 0.05, l1));
    let ends = rc_smooth(RC_DARK0, RC_DARK1, l1) * (1.0 - rc_smooth(RC_LIGHT0, RC_LIGHT1, l1));
    let c1 = ct * (grey + (recolor_chroma_ratio(c, rc) - grey) * coloured) * ends;
    let keep = coloured * rc_smooth(RC_GREY0, RC_GREY1, c);
    let h1 = ht + clamp(wrap_angle(h - hr) * keep, -RC_MAX_HUE, RC_MAX_HUE);
    let nlab = vec3<f32>(l1, c1 * cos(h1), c1 * sin(h1));
    // (to a neutral To colour a hue-only change takes the new chroma too: `SwapK::neutral`, `recolor::shade`)
    let own = vec3<f32>(l1, c * cos(h1), c * sin(h1));
    let turned = own + (nlab - own) * pf(b + SW_TO + 5u);
    return lab + (nlab - lab) * k + (turned - lab) * k_hue;
}

// `SwapK::view` of display colour `d`.
fn swap_view(b: u32, d: vec3<f32>, p: vec2<f32>) -> vec3<f32> {
    let w = swap_member(b, oklab(d), p).y;
    return range_view_color(d, w, vec3<f32>(pf(b + SW_TO), pf(b + SW_TO + 1u), pf(b + SW_TO + 2u)));
}

// `ColorSwaps::apply_at` for output pixel `(x, y)`: the entries in order, then the range view of the one being viewed.
fn color_swaps(d0: vec3<f32>, x: u32, y: u32) -> vec3<f32> {
    let n = pu(F_NSW);
    let view = pu(F_SWV) != 0u;
    if (n == 0u && !view) {
        return d0;
    }
    // (`ColorSwaps::position`: the pixel's centre in long-edge units; unused when no entry has an area)
    var p = vec2<f32>(0.0);
    if (pu(F_SW_AREA) != 0u) {
        let px = f32(x) + 0.5;
        let py = f32(y) + 0.5;
        p = vec2<f32>(pf(F_SW_AFF) * px + pf(F_SW_AFF + 2u) * py + pf(F_SW_AFF + 4u), pf(F_SW_AFF + 1u) * px + pf(F_SW_AFF + 3u) * py + pf(F_SW_AFF + 5u));
    }
    var d = d0;
    if (n > 0u) {
        let lab0 = oklab(d0);
        var lab = lab0;
        for (var k = 0u; k < n; k++) {
            lab = swap_one(F_SW + k * SWAP_WORDS, lab, p);
        }
        if (any(lab != lab0)) {
            d = oklab_inv(lab);
        }
    }
    if (view) {
        return swap_view(F_SWV_W, d, p);
    }
    return d;
}
