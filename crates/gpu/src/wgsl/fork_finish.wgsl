// The fork's own functions of the finish kernel, put before `finish.wgsl` (its `main` stays last): the masks' Recolor and
// grading, and the stages a decontaminated edge runs again (`fork/perf-decontam-gpu.md`: the stages of `main` as
// functions, for `wgsl/decontam.wgsl` to run on the edge's two colours. `main` keeps its own copy, so a render without one
// compiles as before: keep them in step).

// `lightcraft_pipeline::recolor::lightness`.
fn recolor_lightness(l: f32, lr0: f32, lt0: f32) -> f32 {
    let lr = max(lr0, RC_MIN_L);
    let lt = max(lt0, 0.0);
    if (l <= lr) {
        return lt * l / lr;
    }
    let s = min(lt / lr, max(1.0 - lt, 0.0) / max(1.0 - lr, 1e-3));
    return lt + (l - lr) * s;
}

// `lightcraft_pipeline::recolor::chroma_ratio`.
fn recolor_chroma_ratio(c: f32, rc: f32) -> f32 {
    if (rc <= 1e-6) {
        return 0.0;
    }
    let r = max(c / rc, 0.0);
    let span = RC_MAX_CHROMA - 1.0;
    if (r > 1.0) {
        return 1.0 + span * (1.0 - exp(-(r - 1.0) / span));
    }
    return r;
}

// `lightcraft_pipeline::recolor::smooth` (smoothstep, also for e0 >= e1 where WGSL's is undefined).
fn rc_smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// `lightcraft_pipeline::recolor::apply_terms`: terms at `t` (strength, target OkLab, main L, C, hue cos, sin, then
// the window, `Window::terms`: hue towards a smaller and a larger one, saturation floor, hue alone, chroma limits (2), dark).
fn recolor_one(lab: vec3<f32>, t: u32, alpha: f32) -> vec3<f32> {
    let k0 = min(aux[t] * alpha, 1.0);
    if (k0 <= 0.0) {
        return lab;
    }
    let rl = aux[t + 4u];
    let rc = aux[t + 5u];
    let hr = ok_hue(aux[t + 6u], aux[t + 7u]);
    let win_s = aux[t + 10u];
    let win_l = aux[t + 11u];
    let c = length(lab.yz);
    let h = ok_hue(lab.y, lab.z);
    // membership in the main colour
    let coloured = rc_smooth(RC_GREY0, RC_GREY1, rc);
    let turn = wrap_angle(h - hr);
    let dh = abs(turn);
    let win_h = select(aux[t + 8u], aux[t + 9u], turn >= 0.0);
    let gain = aux[t + 14u] * cm_darkness(lab.x);
    let by_hue = 1.0 - rc_smooth(win_h, win_h * 2.0 + 0.1, dh);
    let q = (c / max(lab.x, 0.05)) / max(rc / max(rl, 0.05), 1e-4);
    let by_sat = rc_smooth(win_s * 0.6, win_s * 2.5, q) * rc_smooth(aux[t + 12u] + gain, aux[t + 13u] + gain, c);
    let full = 1.0 + (by_hue * by_sat - 1.0) * coloured;
    let loose = 1.0 - rc_smooth(win_l * 2.0, win_l * 3.2 + 0.1, dh);
    let weak = rc_smooth(RC_HUE_C0, RC_HUE_C1, c) * (1.0 - rc_smooth(RC_HUE_C2, RC_HUE_C3, c));
    let hue_w = max(full, loose * weak * coloured);
    let k = k0 * full;
    let k_hue = k0 * max(hue_w - full, 0.0);
    if (k <= 0.0 && k_hue <= 0.0) {
        return lab;
    }
    let tl = vec3<f32>(aux[t + 1u], aux[t + 2u], aux[t + 3u]);
    let lt = tl.x;
    let ct = length(tl.yz);
    let ht = ok_hue(tl.y, tl.z);
    let l1 = recolor_lightness(lab.x, rl, lt);
    let grey = select(1.0, clamp(l1 / lt, 0.0, 1.0), lt > 1e-6) * (1.0 - rc_smooth(lt, max(lt, 0.95) + 0.05, l1));
    let ends = rc_smooth(RC_DARK0, RC_DARK1, l1) * (1.0 - rc_smooth(RC_LIGHT0, RC_LIGHT1, l1));
    let c1 = ct * (grey + (recolor_chroma_ratio(c, rc) - grey) * coloured) * ends;
    let keep = coloured * rc_smooth(RC_GREY0, RC_GREY1, c);
    let h1 = ht + clamp(wrap_angle(h - hr) * keep, -RC_MAX_HUE, RC_MAX_HUE);
    let nlab = vec3<f32>(l1, c1 * cos(h1), c1 * sin(h1));
    let turned = vec3<f32>(l1, c * cos(h1), c * sin(h1));
    return lab + (nlab - lab) * k + (turned - lab) * k_hue;
}

// Where mask `m`'s alpha at pixel `i` is in `masks`: its planes hold `F_MASK_N` pixels from row `F_MASK_Y0` (a band of
// a render that keeps nothing, `masks::bands`; else the whole frame, from row 0).
fn mask_at(m: u32, i: u32) -> u32 {
    return m * pu(F_MASK_N) + i - pu(F_MASK_Y0) * pu(F_W);
}

// Where pixel `i`'s blurred chromaticity (three values) is in `masks`, after the alphas.
fn chroma_at(i: u32) -> u32 {
    return pu(F_NMASK) * pu(F_MASK_N) + 3u * (i - pu(F_MASK_Y0) * pu(F_W));
}

// Every mask's Recolor at pixel `i`, in mask order (`finish::recolor_pixel`); `d` unchanged where none is on.
fn recolor_masks(d: vec3<f32>, i: u32) -> vec3<f32> {
    var lab = vec3<f32>(0.0);
    var found = false;
    let nm = pu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = masks[mask_at(m, i)];
        let t = pu(F_MASK_OFF) + m * MASK_TERMS + MASK_RECOLOR;
        if (a <= 0.0 || aux[t] <= 0.0) {
            continue;
        }
        if (!found) {
            lab = oklab(d);
            found = true;
        }
        lab = recolor_one(lab, t, a);
    }
    if (!found) {
        return d;
    }
    return oklab_inv(lab);
}

// `recolor_masks` with mask `ok` reading alpha `ov` instead of its own (`NO_MASK`: none; a decontaminated edge's
// layers, `wgsl/decontam.wgsl`).
fn recolor_masks_over(d: vec3<f32>, i: u32, ok: u32, ov: f32) -> vec3<f32> {
    var lab = vec3<f32>(0.0);
    var found = false;
    let nm = pu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = select(masks[mask_at(m, i)], ov, m == ok);
        let t = pu(F_MASK_OFF) + m * MASK_TERMS + MASK_RECOLOR;
        if (a <= 0.0 || aux[t] <= 0.0) {
            continue;
        }
        if (!found) {
            lab = oklab(d);
            found = true;
        }
        lab = recolor_one(lab, t, a);
    }
    if (!found) {
        return d;
    }
    return oklab_inv(lab);
}

// Three-way + global colour grading on OkLab (`craft_develop::colorops::ColorOps::grade`), scaled by `alpha`.
fn grade_lab(lab0: vec3<f32>, wheels: array<vec3<f32>, 4>, blending: f32, balance: f32, alpha: f32) -> vec3<f32> {
    var lab = lab0;
    let m = 0.5 - balance * 0.25;
    let width = 0.15 + blending * 0.5;
    let ws = 1.0 - sstep(m - width, m + width * 0.25, lab.x);
    let wh = sstep(m - width * 0.25, m + width, lab.x);
    let wm = max(1.0 - ws - wh, 0.0);
    let wts = array<f32, 4>(ws, wm, wh, 1.0);
    for (var k = 0u; k < 4u; k++) {
        let wt = wts[k] * alpha;
        let w = wheels[k];
        lab.y += w.x * wt;
        lab.z += w.y * wt;
        lab.x += w.z * wt;
    }
    return lab;
}

// Every mask's local colour grading at pixel `i`, in mask order (`finish::grade_pixel`); mask `ok` reads alpha `ov`.
fn grade_masks_over(d: vec3<f32>, i: u32, ok: u32, ov: f32) -> vec3<f32> {
    var lab = vec3<f32>(0.0);
    var found = false;
    let nm = pu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = select(masks[mask_at(m, i)], ov, m == ok);
        let t = pu(F_MASK_OFF) + m * MASK_TERMS + MASK_GRADING;
        if (a <= 0.0 || aux[t] <= 0.0) {
            continue;
        }
        if (!found) {
            lab = oklab(d);
            found = true;
        }
        let wheels = array<vec3<f32>, 4>(
            vec3<f32>(aux[t + 1u], aux[t + 2u], aux[t + 3u]),
            vec3<f32>(aux[t + 4u], aux[t + 5u], aux[t + 6u]),
            vec3<f32>(aux[t + 7u], aux[t + 8u], aux[t + 9u]),
            vec3<f32>(aux[t + 10u], aux[t + 11u], aux[t + 12u]),
        );
        lab = grade_lab(lab, wheels, aux[t + 13u], aux[t + 14u], a);
    }
    if (!found) {
        return d;
    }
    return oklab_inv(lab);
}

fn grade_masks(d: vec3<f32>, i: u32) -> vec3<f32> {
    return grade_masks_over(d, i, 0xffffffffu, 0.0);
}

// The masks' summed terms at a pixel (`finish::PixelLocalTerms`).
struct Local {
    v: array<f32, MASK_SUMS>,
    tint_on: bool,
    tint_dir: vec2<f32>,
    tint_amt: f32,
}

// No mask's alpha is replaced (`local_terms`, `recolor_masks`).
const NO_MASK: u32 = 0xffffffffu;

// The sum of the masks' terms at pixel `i` (`finish::pixel_local_terms`); mask `ok` reads alpha `ov` instead of its own.
fn local_terms(i: u32, ok: u32, ov: f32) -> Local {
    var r: Local;
    let nm = pu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = select(masks[mask_at(m, i)], ov, m == ok);
        if (a <= 0.0) {
            continue;
        }
        let t = pu(F_MASK_OFF) + m * MASK_TERMS;
        for (var k = 0u; k < MASK_SUMS; k++) {
            r.v[k] += a * aux[t + k];
        }
        if (aux[t + MASK_SUMS] > 0.0) {
            r.tint_on = true;
            r.tint_dir = vec2<f32>(aux[t + MASK_SUMS + 1u], aux[t + MASK_SUMS + 2u]);
            r.tint_amt = a * aux[t + MASK_SUMS + 3u];
        }
    }
    return r;
}

// The scene-linear edits of colour `raw` at pixel `i` with terms `lt` (`finish::adjust_scene_pixel`): the colour and
// its log luminance.
fn scene_pixel(raw: vec3<f32>, i: u32, lt: Local) -> vec4<f32> {
    let gain = pf(F_GAIN);
    let ev = pf(F_EV);
    var c = raw;
    if (gain != 1.0) {
        c = c * gain;
    }
    var shoulder = exposure_scale(c, gain, pf(F_EXPO_KNEE));
    let l_pre = log_l[i];
    let l0 = l_pre + ev;
    let l_exp = lt.v[0];
    let l_temp = lt.v[1];
    let l_tint = lt.v[2];
    let l_noise = lt.v[14];
    // --- local Moiré (and the colour part of Noise): chromaticity towards its blur
    let mt = clamp(lt.v[15] + 0.5 * max(l_noise, 0.0), -1.0, 1.0);
    if (mt != 0.0 && pu(F_HAS_CHROMA) != 0u) {
        let y = lum2020(c);
        let ch0 = raw / max(lum2020(raw), 1e-6);
        let o = chroma_at(i);
        let cb = vec3<f32>(masks[o], masks[o + 1u], masks[o + 2u]);
        c = max((ch0 + (cb - ch0) * mt) * y, vec3<f32>(0.0));
    }
    // --- local Defringe: desaturate purple / green fringes along edges
    let df = clamp(lt.v[16], 0.0, 1.0);
    if (df > 0.0 && pu(F_HAS_TEX) != 0u) {
        let yd = max(lum2020(c), 1e-6);
        let purple = (min(c.x, c.z) - c.y) / yd;
        let green = (c.y - max(c.x, c.z)) / yd;
        let k = df * sstep(0.04, 0.3, abs(l_pre - tex[i])) * max(sstep(0.02, 0.2, purple), sstep(0.02, 0.2, green));
        if (k > 0.0) {
            let y = lum2020(c);
            c = c + (y - c) * k;
        }
    }

    // --- dehaze (scene linear)
    let dz = pf(F_DEHAZE) + lt.v[10];
    if (dz != 0.0 && pu(F_HAS_DARK) != 0u) {
        // the dark channel is a blur, not a patch minimum: never attribute more veil than the
        // pixel's own minimum channel, or dark pixels next to bright ones crush to black (#2504)
        let air = pf(F_AIR);
        let cmin = min(c.x, min(c.y, c.z));
        let d = clamp(min(select(0.0, dark[i] / pf(F_AIR_PRE), pf(F_AIR_PRE) > 0.0), select(0.0, cmin / air, air > 0.0)), 0.0, 1.0);
        if (dz > 0.0) {
            let t = max(1.0 - 0.95 * min(dz, 1.0) * d, 0.12);
            c = max((c - air * (1.0 - t)) / t, vec3<f32>(0.0));
        } else {
            let k = min(-dz, 1.0) * 0.7 * (0.35 + 0.65 * d);
            let air_c = air * exposure_scale(vec3<f32>(air), gain, pf(F_EXPO_KNEE));
            c = c * shoulder;
            shoulder = 1.0;
            c = c + (air_c * 0.9 - c) * k;
        }
    }
    c = c * shoulder;

    // --- local exposure / temp / tint
    if (l_exp != 0.0) {
        let lg = exp2(l_exp);
        c = c * lg;
        c = c * exposure_scale(c, lg, pf(F_EXPO_KNEE));
    }
    if (l_temp != 0.0 || l_tint != 0.0) {
        let y0 = lum2020(c);
        c = vec3<f32>(c.x * (1.0 + 0.3 * l_temp), c.y * (1.0 - 0.22 * l_tint), c.z * max(1.0 - 0.3 * l_temp, 0.0));
        let y1 = max(lum2020(c), 1e-9);
        c = c * y0 / y1;
    }
    // (fork, issue #317: Relight's beams, light added on top in the light's own colour)
    let added = max(vec3<f32>(lt.v[17], lt.v[18], lt.v[19]), vec3<f32>(0.0));
    let has_added = lt.v[17] != 0.0 || lt.v[18] != 0.0 || lt.v[19] != 0.0;
    if (has_added) {
        c = c + added;
    }

    var l1 = l0;
    if (dz != 0.0 || l_exp != 0.0 || has_added || (pf(F_EXPO_KNEE) > 0.0 && gain > 1.0)) {
        l1 = log_lum(c);
    }
    return vec4<f32>(c, l1);
}

// The local tone stage's change of log luminance (`finish::local_tone_delta`) at pixel `i`.
fn tone_delta(i: u32, base: f32, l1: f32, lt: Local) -> f32 {
    let l_pre = log_l[i];
    let l_noise = lt.v[14];
    var delta = 0.0;
    let hh = pf(F_HL) + lt.v[4];
    let ss = pf(F_SH) + lt.v[5];
    if (hh != 0.0 || ss != 0.0) {
        // (official's Highlights relative to the frame's range, where it runs: `hs_range_highlights` takes them instead)
        let ranged = pu(F_HS_RANGE) != 0u;
        let hp = select(hh, 0.0, ranged);
        if (pu(F_TONE_V3) != 0u) {
            let ws = 1.0 - sstep(-5.0, 1.5, base);
            let wh = sstep(-1.4, 2.8, base);
            var lift = hp * 1.7 * wh;
            if (lift > 0.0) {
                // same shoulder as finish.rs (KNEE 1.0, WHITE 2.45)
                let lifted = base + lift;
                if (lifted > 1.0) {
                    let shoulder = 1.0 + 1.45 * tanh((lifted - 1.0) / 1.45);
                    lift = max(shoulder - base, 0.0);
                }
            }
            delta += ss * 1.7 * ws + lift;
        } else {
            let ws = 1.0 - sstep(-4.8, 0.3, base);
            let wh = sstep(-1.0, 2.8, base);
            delta += ss * 1.7 * ws * sqrt(ws) + hp * 1.7 * wh;
        }
        if (ranged) {
            delta += hs_range_highlights(hh, base);
        }
    }
    if (pu(F_TONE_V3) == 0u) {
        if (lt.v[6] != 0.0) {
            delta += lt.v[6] * 0.8 * sstep(0.5, 3.0, l1);
        }
        if (lt.v[7] != 0.0) {
            delta += lt.v[7] * 0.8 * (1.0 - sstep(-6.0, -1.5, l1));
        }
    }
    if (lt.v[3] != 0.0) {
        delta += lt.v[3] * 0.14 * clamp(l1, -6.0, 4.0);
    }
    let cl = pf(F_CLAR) + lt.v[9];
    if (cl != 0.0 && pu(F_HAS_CLAR) != 0u) {
        let det = clamp(l_pre - clar[i], -2.5, 2.5);
        let q = base / 3.2;
        let mid = exp(-(q * q));
        delta += cl * 0.85 * det * (0.35 + 0.65 * mid);
    }
    let tx = pf(F_TEX) + lt.v[8];
    let sp = lt.v[13] * 0.6 + pf(F_SHARPEN);
    let v3 = pu(F_TONE_V3) != 0u;
    if ((tx != 0.0 || (sp != 0.0 && !v3)) && pu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        let tame = 1.0 - 0.6 * sstep(0.4, 1.6, abs(det));
        delta += tx * 1.1 * clamp(det, -1.0, 1.0) * tame;
        if (sp != 0.0 && !v3) {
            let sm = pf(F_SHARPEN_MASK);
            var mk = 1.0;
            if (sm > 0.0) {
                mk = sstep(sm * 0.25, sm * 0.25 + 0.15, abs(det));
            }
            delta += sp * 1.3 * clamp(det, -0.8, 0.8) * mk;
        }
    }
    // process V3: sharpening has a band of its own at the Radius slider's scale (`finish::local_tone_delta`)
    if (sp != 0.0 && v3 && pu(F_HAS_SHARP) != 0u) {
        let det = l_pre - tex[pu(F_SHARP_OFF) + i];
        let sm = pf(F_SHARPEN_MASK);
        var mk = 1.0;
        if (sm > 0.0) {
            mk = sstep(sm * 0.08, sm * 0.08 + 0.08, abs(det)); // (V3: `finish::local_tone_delta`)
        }
        // `finish::sharpen_gain` (SHARPEN_GAIN), `finish::sharpen_mix` (`SHARPEN_MIX_LO` / `_HI`)
        let sd = pf(F_SHARPEN_DETAIL);
        let mixv = sd + (1.0 - sd) * sstep(0.03, 0.15, abs(det));
        delta += sp * pf(F_SHARPEN_GAIN) * clamp(det, -0.8, 0.8) * mk * mixv;
    }
    // local Noise: smooth (or, negative, boost) small-amplitude detail, keep edges
    if (l_noise != 0.0 && pu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        delta -= clamp(l_noise, -1.0, 1.0) * 0.9 * det * (1.0 - sstep(0.1, 0.5, abs(det)));
    }
    return delta;
}

// Process V3+ mask local Whites and Blacks on display-linear Rec.2020 (`finish::local_whites_blacks`).
fn local_whites_blacks(d0: vec3<f32>, whites: f32, blacks: f32, peak_in: f32) -> vec3<f32> {
    var d = d0;
    let w = clamp(whites, -2.0, 2.0);
    let b = clamp(blacks, -2.0, 2.0);
    let peak = max(peak_in, 1.0);
    if (w != 0.0) {
        let y = lum2020(d);
        if (y > 0.125) {
            let w_ev = select(0.70 * w, 0.75 * w, w >= 0.0);
            var o = y * exp2(w_ev * sstep(-3.0, 0.0, log2(y)));
            if (w > 0.0) {
                if (peak > 1.0) {
                    let knee = max(0.95, y);
                    if (o > knee && knee < peak) {
                        let r = peak - knee;
                        o = knee + r * (1.0 - exp(-(o - knee) / r));
                    }
                } else {
                    let knee = max(0.96, y);
                    if (o > knee && knee < 1.0) {
                        let h = 1.0 - knee;
                        let s = min(o - knee, 2.0 * h);
                        o = knee + s - s * s / (4.0 * h);
                    }
                }
            }
            o = clamp(o, 0.0, peak);
            d = d * (o / y);
            let mx = max(d.x, max(d.y, d.z));
            if (mx > peak) {
                let t = clamp((mx - peak) / max(mx - o, 1e-6), 0.0, 1.0);
                d = d + (o - d) * t;
            }
        }
    }
    if (b < -1e-6) {
        let y = lum2020(d);
        if (y > 1e-9 && y < 1.0) {
            let k = (-b) * 0.75 * 0.035;
            let e = max(0.004 * min(-b, 1.0), 1e-7);
            let s0 = ((-k) + sqrt(k * k + e * e)) * 0.5;
            let s1 = ((1.0 - k) + sqrt((1.0 - k) * (1.0 - k) + e * e)) * 0.5;
            let sy = ((y - k) + sqrt((y - k) * (y - k) + e * e)) * 0.5;
            let o = clamp((sy - s0) / max(s1 - s0, 1e-6), 0.0, 1.0);
            d = d * (o / y);
        }
    } else if (b > 0.0) {
        let k = min(b * 0.03, 0.5);
        d = d + k * (vec3<f32>(1.0) - clamp(d, vec3<f32>(0.0), vec3<f32>(1.0)));
    }
    return d;
}

// A scene colour after the local tone stage (`base`: its tone base) to display linear, before the colour edits:
// calibration, the tone map, process V4's Contrast and Blacks, official's mixer stage, V18's tone curves (`finish_with`'s `to_tone` and
// `to_curved`).
fn to_display(c0: vec3<f32>, base: f32) -> vec3<f32> {
    let peak = pf(F_PEAK);
    var c = c0;
    // --- calibration (scene linear, before the tone map)
    if (pu(F_CALIB) != 0u || pf(F_SHADOW_TINT) != 0.0) {
        c = calibrate(c);
    }

    // --- tone map: on luminance with highlight desaturation, or Apple ProRAW's in Lightroom's
    // chain (per channel, with its Highlights / Shadows)
    var d = vec3<f32>(0.0);
    if (pu(F_TONE_RGB) != 0u) {
        d = proraw_tone(c, base);
    } else {
        let yl = lum2020(c);
        let o = tone_apply(yl);
        if (pu(F_MONOTONE_CHROMA) != 0u) {
            if (yl > 1e-9) {
                d = monotone_chroma(c / yl - vec3<f32>(1.0), o, peak);
            }
        } else {
            if (pu(F_RGB_TONE) != 0u) {
                d = rgb_tone(c);
            } else if (yl > 1e-9) {
                d = c * o / yl;
            }
            let k = chroma_scale(o);
            if (k != 1.0) {
                d = vec3<f32>(o) + (d - vec3<f32>(o)) * k;
            }
            let mx = max(d.x, max(d.y, d.z));
            if (mx > peak) {
                let t = clamp((mx - peak) / max(mx - o, 1e-6), 0.0, 1.0);
                d = d + (o - d) * t;
            }
        }
    }

    // --- process V4: calibrated Contrast, Blacks
    if (pu(F_LIGHT_OPS) != 0u) {
        d = light_ops(d);
    }

    // --- official's mixer stage where it runs, then process V18's tone curves
    if (pu(F_MSTAGE) != 0u) {
        d = mixer_stage(d);
    }
    if (pu(F_STAGE) != 0u) {
        d = curve_stage(d);
    }

    return d;
}

// The colour edits of display colour `d0` at pixel `i` with terms `lt`; mask `ok` reads alpha `ov` (`finish_with`'s
// `colour`).
fn colour_pixel(d0: vec3<f32>, i: u32, lt: Local, ok: u32, ov: f32) -> vec3<f32> {
    var d = color_ops(d0, lt.v[11], lt.v[12]);
    if (lt.tint_on) {
        let lab = oklab(d);
        d = oklab_inv(vec3<f32>(lab.x, lab.y + lt.tint_dir.x * 0.08 * lt.tint_amt, lab.z + lt.tint_dir.y * 0.08 * lt.tint_amt));
    }
    d = recolor_masks_over(d, i, ok, ov);
    return grade_masks_over(d, i, ok, ov);
}
