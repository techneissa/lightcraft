// Mask evaluation (`lightcraft_pipeline::masks`): one component shape → `c`, then combined into
// the mask's alpha plane. Bindings: img (rgb, pre-exposure), log_l, aux (shape data), c, alpha.

// Point k of the position grid in aux (long-edge units).
fn grid_point(k: u32) -> vec2<f32> {
    return vec2<f32>(aux[2u * k], aux[2u * k + 1u]);
}

// Position of output pixel (x, y) in long-edge units through a warp, from the position grid
// (`masks::grid::PosGrid::fill`, `gpu_table`): P[19..25] = ox, oy, i0, j0, points per row, cell.
fn grid_pos(x: u32, y: u32) -> vec2<f32> {
    let cell = pu(24u);
    let gx = x + pu(19u);
    let gy = y + pu(20u);
    let s = pu(23u);
    let k = (gy / cell - pu(22u)) * s + gx / cell - pu(21u);
    let fx = (f32(gx % cell) + 0.5) / f32(cell);
    let fy = (f32(gy % cell) + 0.5) / f32(cell);
    let a = grid_point(k) + (grid_point(k + s) - grid_point(k)) * fy;
    let b = grid_point(k + 1u) + (grid_point(k + s + 1u) - grid_point(k + 1u)) * fy;
    return a + (b - a) * fx;
}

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
            // Shared OkLab colour matcher (`lightcraft_pipeline::color_match::ColorMatch`, 9 words per sample in aux)
            // saturation from the scene colour, as the legacy matcher's chroma ratio (the tone map would drain a
            // lit side's: `color_range::fill`)
            let lab = oklab(c / (1.0 + c));
            let scene = oklab(c);
            let sat = length(scene.yz) / max(scene.x, 0.05);
            var best = 0.0;
            for (var k = 0u; k < cnt; k++) {
                let o = 9u * k;
                let w = match_member_sat(
                    lab,
                    sat,
                    aux[o], aux[o + 1u], aux[o + 2u], aux[o + 3u], aux[o + 4u],
                    aux[o + 5u], aux[o + 6u], aux[o + 7u], aux[o + 8u],
                ).x;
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

// One brush stroke stamped inside its bounding box into `c` (`masks::brush`'s `stamp`): one dab is
// five words in aux (x, y, r, hard, flow), pen pressure already applied. P: w, the frame rows `c`
// holds (1: past its last, 2: its first; `masks::Cut`), (unused 3..9), box x0, y0, x1, y1 (10..13,
// in the frame; y0 on one of the whole box's tile rows), dab count, density, erase (14..16), the edge
// feathered by stroke (17, process V10: the Flow build-up times the highest dab falloff,
// `masks::feather_dab`): the stroke is combined into `c` (max, or subtract when erasing). (Auto Mask
// strokes are stamped on the CPU.)
//
// Each 16 × 16 tile first picks, 256 dabs at a time, the dabs that reach it into workgroup memory:
// a pixel then reads the few dabs near it, not every dab of the stroke. A stroke's coverage is a
// product over its dabs, so the order of the picked ones does not matter.
var<workgroup> near_dabs: array<u32, 256>;
var<workgroup> near_count: atomic<u32>;
var<workgroup> dab_count: u32;

@compute @workgroup_size(16, 16)
fn stroke(@builtin(global_invocation_id) g: vec3<u32>, @builtin(local_invocation_index) li: u32, @builtin(workgroup_id) wid: vec3<u32>) {
    let w = pu(0u);
    let h = pu(1u);
    let x = pu(10u) + g.x;
    let y = pu(11u) + g.y;
    let inside = x < pu(12u) && y < pu(13u) && x < w && y < h && y >= pu(2u);
    let tx0 = f32(pu(10u) + wid.x * 16u);
    let ty0 = f32(pu(11u) + wid.y * 16u);
    let px = f32(x) + 0.5;
    let py = f32(y) + 0.5;
    if (li == 0u) {
        dab_count = pu(14u);
    }
    workgroupBarrier();
    let cnt = workgroupUniformLoad(&dab_count);
    let by_stroke = pu(17u) != 0u;
    var keep = 1.0;
    var edge = 0.0;
    for (var base = 0u; base < cnt; base += 256u) {
        if (li == 0u) {
            atomicStore(&near_count, 0u);
        }
        workgroupBarrier();
        let j = base + li;
        if (j < cnt) {
            let o = 5u * j;
            let r = aux[o + 2u];
            let dx = aux[o];
            let dy = aux[o + 1u];
            // (the tile's pixel centres lie within [tx0 + 0.5, tx0 + 15.5]: a dab farther than r misses them all)
            if (dx + r >= tx0 && dx - r <= tx0 + 16.0 && dy + r >= ty0 && dy - r <= ty0 + 16.0) {
                let k = atomicAdd(&near_count, 1u);
                near_dabs[k] = j;
            }
        }
        workgroupBarrier();
        let m = atomicLoad(&near_count);
        if (inside) {
            for (var q = 0u; q < m; q++) {
                let o = 5u * near_dabs[q];
                let dx = px - aux[o];
                let dy = py - aux[o + 1u];
                let r = aux[o + 2u];
                let dd = sqrt(dx * dx + dy * dy);
                if (dd > r) {
                    continue;
                }
                var a = 1.0;
                if (dd > aux[o + 3u]) {
                    a = 1.0 - sstep(aux[o + 3u], r, dd);
                }
                let flow = aux[o + 4u];
                if (by_stroke) {
                    // masks::feather_dab: a dab with no Flow changes neither
                    if (flow > 0.0) {
                        keep *= 1.0 - flow;
                        edge = max(edge, a);
                    }
                } else {
                    keep *= 1.0 - a * flow;
                }
            }
        }
        // (the next batch overwrites the list)
        workgroupBarrier();
    }
    if (inside) {
        let i = (y - pu(2u)) * w + x;
        var cover = 1.0 - keep;
        if (by_stroke) {
            // masks::stroke_coverage
            cover = cover * edge;
        }
        let sa = min(cover, bitcast<f32>(pu(15u)));
        if (pu(16u) != 0u) {
            c[i] = c[i] * (1.0 - sa);
        } else {
            c[i] = max(c[i], sa);
        }
    }
}
