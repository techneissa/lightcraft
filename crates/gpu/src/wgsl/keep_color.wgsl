// Keep Color (fork, issue #492): `lightcraft_pipeline::keep_color`, step by step.
// Uses the shared OkLab colour matcher (`wgsl/color_match.wgsl`: `match_member`, `area_weight`, `range_view_color`).

fn keep_color_stage(d0: vec3<f32>, x: u32, y: u32) -> vec3<f32> {
    let n = pu(F_KC_N);
    if (n == 0u) {
        return d0;
    }
    let view = pu(F_KC_VIEW) != 0u;
    let amount = pf(F_KC_P);
    let boost = pf(F_KC_P + 1u);
    if (!view && amount <= 0.0 && boost <= 0.0) {
        return d0;
    }
    let lab = oklab(d0);
    var a = 1.0;
    if (pf(F_KC_AREA) != 0.0) {
        let px = f32(x) + 0.5;
        let py = f32(y) + 0.5;
        let p = vec2<f32>(
            pf(F_KC_AFF) * px + pf(F_KC_AFF + 2u) * py + pf(F_KC_AFF + 4u),
            pf(F_KC_AFF + 1u) * px + pf(F_KC_AFF + 3u) * py + pf(F_KC_AFF + 5u),
        );
        a = area_weight(
            pf(F_KC_AREA),
            pf(F_KC_AREA + 1u),
            pf(F_KC_AREA + 2u),
            pf(F_KC_AREA + 3u),
            pf(F_KC_AREA + 4u),
            pf(F_KC_AREA + 5u),
            pf(F_KC_AREA + 6u),
            pf(F_KC_AREA + 7u),
            p,
        );
    }
    var w = 0.0;
    if (a > 0.0) {
        for (var k = 0u; k < n; k++) {
            let b = F_KC_M + k * MATCH_WORDS;
            let mw = match_member(
                lab,
                pf(b), pf(b + 1u), pf(b + 2u), pf(b + 3u), pf(b + 4u),
                pf(b + 5u), pf(b + 6u), pf(b + 7u), pf(b + 8u),
            ).x;
            w = max(w, mw);
        }
        w = w * a;
    }
    if (view) {
        let accent = vec3<f32>(pf(F_KC_ACC), pf(F_KC_ACC + 1u), pf(F_KC_ACC + 2u));
        return range_view_color(d0, w, accent);
    }
    let rest = (1.0 - w) * amount;
    if (rest <= 0.0 && (boost <= 0.0 || w <= 0.0)) {
        return d0;
    }
    let k_boost = 1.0 + boost * KC_BOOST_SCALE * w;
    let base = vec3<f32>(lab.x, lab.y * k_boost, lab.z * k_boost);
    if (rest <= 0.0) {
        return oklab_inv(base);
    }
    let c = length(lab.yz);
    let h = ok_hue(lab.y, lab.z);
    let bw_w = band_weights(h);
    var mix = 0.0;
    for (var i = 0u; i < 8u; i++) {
        mix += bw_w[i] * pf(F_KC_BW + i);
    }
    let l_bw = max(lab.x + mix * min(c / 0.2, 1.0) * 0.25, 0.0);
    let ends = sstep(0.0, 0.15, l_bw) * (1.0 - sstep(0.85, 1.0, l_bw));
    let bw_lab = vec3<f32>(l_bw, pf(F_KC_P + 2u) * ends, pf(F_KC_P + 3u) * ends);
    return oklab_inv(base + (bw_lab - base) * rest);
}
