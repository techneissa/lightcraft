// The histogram (`Histogram::of_srgb8`) of a region of the packed RGBA8 output, on the same
// sampling grid: every STEP-th pixel of every STEP-th row. Bindings: px (packed RGBA8), bins
// (r | g | b | luma, 256 each, then the total; cleared beforehand).
// P: W (image width), X0, Y0 (region origin), NX, NY (sampled columns / rows), STEP,
//    HAS_MAT (0 or 1), then optional 3×3 row-major display-linear → sRGB-linear matrix (P[7..16]).

fn hist_srgb_to_lin(x: f32) -> f32 {
    if (x <= 0.04045) {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn hist_lin_to_srgb(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if (c <= 0.0031308) {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

@compute @workgroup_size(16, 16)
fn histogram(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= pu(3u) || g.y >= pu(4u)) {
        return;
    }
    let step = pu(5u);
    let x = pu(1u) + g.x * step;
    let y = pu(2u) + g.y * step;
    let p = px[y * pu(0u) + x];
    var r = p & 255u;
    var gg = (p >> 8u) & 255u;
    var b = (p >> 16u) & 255u;
    if (pu(6u) != 0u) {
        let lin = vec3<f32>(
            hist_srgb_to_lin(f32(r) / 255.0),
            hist_srgb_to_lin(f32(gg) / 255.0),
            hist_srgb_to_lin(f32(b) / 255.0),
        );
        let m = array<vec3<f32>, 3>(
            vec3<f32>(pf(7u), pf(8u), pf(9u)),
            vec3<f32>(pf(10u), pf(11u), pf(12u)),
            vec3<f32>(pf(13u), pf(14u), pf(15u)),
        );
        let s = mul3(m, lin);
        r = u32(clamp(hist_lin_to_srgb(s.x) * 255.0 + 0.5, 0.0, 255.0));
        gg = u32(clamp(hist_lin_to_srgb(s.y) * 255.0 + 0.5, 0.0, 255.0));
        b = u32(clamp(hist_lin_to_srgb(s.z) * 255.0 + 0.5, 0.0, 255.0));
    }
    atomicAdd(&bins[r], 1u);
    atomicAdd(&bins[256u + gg], 1u);
    atomicAdd(&bins[512u + b], 1u);
    let l = min((r * 54u + gg * 183u + b * 19u) >> 8u, 255u);
    atomicAdd(&bins[768u + l], 1u);
    atomicAdd(&bins[1024u], 1u);
}
