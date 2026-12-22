// Mask evaluation (`lightcraft_pipeline::masks`): one component shape → `c`, then combined into
// the mask's alpha plane. Bindings: img (rgb, pre-exposure), log_l, aux (shape data), c, alpha.

// Position of output pixel (x, y) in long-edge units: P[4..10] = affine (a, b, c, d, e, f), or with
// P[18] ≠ 0 the position grid.
fn pos(x: u32, y: u32) -> vec2<f32> {
    if (pu(18u) != 0u) {
        return grid_pos(x, y);
    }
    let px = f32(x) + 0.5;
    let py = f32(y) + 0.5;
    return vec2<f32>(pf(4u) * px + pf(6u) * py + pf(8u), pf(5u) * px + pf(7u) * py + pf(9u));
}

// P: w, h (the rows of `c`), kind, invert, affine[6], then per kind:
//   0 linear: a.xy, d.xy, |d|²         1 radial: centre.xy, cos, sin, rx, ry, feather, invert
//   (0 and 1: then P[18] = grid, P[19..25] its table: see `grid_pos`)
//   2 luminance range: lo, hi, lo feather, hi feather, ev
//   3 colour range: tol, gain, sample count (`masks::color_range::Key`s in aux, 8 values each)
//   4 depth range: lo, hi, lo feather, hi feather, near, far, fw, fh (`field.ln_z` in aux; P[4..10] = out_to_norm)
//   (brush strokes: see `stroke`)
// and P[25]: the frame row of `c`'s first (`masks::Cut`: `c` holds rows of the frame, `img` and `log_l` all of it).
// `masks::color_range::L_FLOOR`.
const CR_L_FLOOR: f32 = 0.1;

@compute @workgroup_size(16, 16)
fn shape(@builtin(global_invocation_id) g: vec3<u32>) {
    let w = pu(0u);
    let h = pu(1u);
    if (g.x >= w || g.y >= h) {
        return;
    }
    let i = g.y * w + g.x;
    // (the pixel in the frame)
    let y = g.y + pu(25u);
    let j = y * w + g.x;
    let kind = pu(2u);
    var v = 0.0;
    if (kind == 0u) {
        let p = pos(g.x, y);
        let a = vec2<f32>(pf(10u), pf(11u));
        let d = vec2<f32>(pf(12u), pf(13u));
        let t = dot(p - a, d) / pf(14u);
        v = 1.0 - sstep(0.0, 1.0, t);
    } else if (kind == 1u) {
        let p = pos(g.x, y);
        let d = p - vec2<f32>(pf(10u), pf(11u));
        let co = pf(12u);
        let s = pf(13u);
        let ax = d.x * co - d.y * s;
        let ay = d.x * s + d.y * co;
        let qx = ax / pf(14u);
        let qy = ay / pf(15u);
        let r = sqrt(qx * qx + qy * qy);
        let f = pf(16u);
        v = 1.0 - sstep(1.0 - max(f, 0.01), 1.0, r);
        if (pu(17u) != 0u) {
            v = 1.0 - v;
        }
    } else if (kind == 2u) {
        let lo = pf(10u);
        let hi = pf(11u);
        let l = clamp((log_l[j] + pf(14u) + 8.0) / 12.0, 0.0, 1.0);
        v = sstep(lo - pf(12u), lo, l) * (1.0 - sstep(hi, hi + pf(13u), l));
    } else if (kind == 3u) {
        let gain = pf(11u);
        let cnt = pu(12u);
        let c = vec3<f32>(img[3u * j], img[3u * j + 1u], img[3u * j + 2u]) * gain;
        if (pu(13u) != 0u) {
            // Shared OkLab colour matcher (`lightcraft_pipeline::color_match::ColorMatch`, `MATCH_WORDS` per sample in aux)
            // saturation, the limits' chroma and the hue from the scene colour, as the legacy matcher's chroma ratio (the tone map would drain a
            // lit side's: `color_range::scene_colour`)
            let lab = oklab(c / (1.0 + c));
            let scene = oklab(c);
            let sat = length(scene.yz) / max(scene.x, 0.05);
            let measured = vec3<f32>(sat, sat * clamp(scene.x, 0.0, 1.0), ok_hue(scene.y, scene.z));
            var best = 0.0;
            for (var k = 0u; k < cnt; k++) {
                var key: MatchKey;
                for (var n = 0u; n < MATCH_WORDS; n++) {
                    key[n] = aux[MATCH_WORDS * k + n];
                }
                let w = match_member_scene(lab, measured, key).x;
                best = max(best, w);
            }
            v = best;
        } else {
            // Legacy matcher for Color Range masks saved before issue #491 (8 words per sample in aux)
            let tol = pf(10u);
            let lab = oklab(c);
            let ab = lab.yz / sqrt(lab.x * lab.x + CR_L_FLOOR * CR_L_FLOOR);
            let l = oklab(c / (1.0 + c)).x;
            var best = 3.402823e38;
            for (var k = 0u; k < cnt; k++) {
                let o = 8u * k;
                let d = ab - vec2<f32>(aux[o], aux[o + 1u]);
                let u = vec2<f32>(aux[o + 3u], aux[o + 4u]);
                let along = (d.x * u.x + d.y * u.y) * aux[o + 5u];
                let across = (d.y * u.x - d.x * u.y) * aux[o + 6u];
                let dl = (l - aux[o + 2u]) * aux[o + 7u];
                best = min(best, sqrt(along * along + across * across + dl * dl));
            }
            v = 1.0 - sstep(tol * 0.5, tol, best);
        }
    } else if (kind == 4u) {
        let fw = pu(16u);
        let fh = pu(17u);
        if (fw > 0u && fh > 0u) {
            let px = f32(g.x) + 0.5;
            let py = f32(y) + 0.5;
            let u = pf(4u) * px + pf(6u) * py + pf(8u);
            let vc = pf(5u) * px + pf(7u) * py + pf(9u);
            let fx = clamp(u * f32(fw) - 0.5, 0.0, f32(fw - 1u));
            let fy = clamp(vc * f32(fh) - 0.5, 0.0, f32(fh - 1u));
            let x0 = u32(floor(fx));
            let y0 = u32(floor(fy));
            let x1 = min(x0 + 1u, fw - 1u);
            let y1 = min(y0 + 1u, fh - 1u);
            let tx = fx - f32(x0);
            let ty = fy - f32(y0);
            let a0 = aux[y0 * fw + x0] + (aux[y0 * fw + x1] - aux[y0 * fw + x0]) * tx;
            let a1 = aux[y1 * fw + x0] + (aux[y1 * fw + x1] - aux[y1 * fw + x0]) * tx;
            let lz = a0 + (a1 - a0) * ty;
            let near = pf(14u);
            let far = pf(15u);
            let span = far - near;
            let d = select(0.5, clamp((lz - near) / span, 0.0, 1.0), span > 1e-6);
            let lo = pf(10u);
            let hi = pf(11u);
            let lf = pf(12u);
            let hf = pf(13u);
            let low = select(sstep(lo - lf, lo, d), select(0.0, 1.0, d >= lo), lf <= 1e-6);
            let high = select(1.0 - sstep(hi, hi + hf, d), select(0.0, 1.0, d <= hi), hf <= 1e-6);
            v = low * high;
        }
    }
    if (pu(3u) != 0u) {
        v = 1.0 - v;
    }
    c[i] = v;
}

// Combine `c` into mask plane P[2]: P[3] = 0 copy, 1 add (max), 2 subtract, 3 intersect.
@compute @workgroup_size(256)
fn combine(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    let n = pu(0u);
    if (i >= n) {
        return;
    }
    let j = pu(2u) * n + i;
    let op = pu(3u);
    let a = alpha[j];
    let v = c[i];
    if (op == 0u) {
        alpha[j] = v;
    } else if (op == 1u) {
        alpha[j] = max(a, v);
    } else if (op == 2u) {
        alpha[j] = a * (1.0 - v);
    } else {
        alpha[j] = a * v;
    }
}

// Finish mask plane P[2]: P[3] = invert, P[4] = amount (applied when ≠ 1).
@compute @workgroup_size(256)
fn finalize(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    let n = pu(0u);
    if (i >= n) {
        return;
    }
    let j = pu(2u) * n + i;
    var a = alpha[j];
    if (pu(3u) != 0u) {
        a = 1.0 - a;
    }
    let amt = pf(4u);
    if (abs(amt - 1.0) > 1e-6) {
        a = a * amt;
    }
    alpha[j] = a;
}
