// 3-channel colour guided filter (`lightcraft_pipeline::masks::guided_color`) for Refine Edges.
// Bindings: g, p, u, v, w (read-only), dst0, dst1 (read-write).
// P[0] = pixel count.

fn ld3_g(i: u32) -> vec3<f32> {
    let o = 3u * i;
    return vec3<f32>(g[o], g[o + 1u], g[o + 2u]);
}

fn ld3_u(i: u32) -> vec3<f32> {
    let o = 3u * i;
    return vec3<f32>(u[o], u[o + 1u], u[o + 2u]);
}

fn ld3_v(i: u32) -> vec3<f32> {
    let o = 3u * i;
    return vec3<f32>(v[o], v[o + 1u], v[o + 2u]);
}

fn ld3_w(i: u32) -> vec3<f32> {
    let o = 3u * i;
    return vec3<f32>(w[o], w[o + 1u], w[o + 2u]);
}

fn st3_0(i: u32, val: vec3<f32>) {
    let o = 3u * i;
    dst0[o] = val.x;
    dst0[o + 1u] = val.y;
    dst0[o + 2u] = val.z;
}

fn st3_1(i: u32, val: vec3<f32>) {
    let o = 3u * i;
    dst1[o] = val.x;
    dst1[o + 1u] = val.y;
    dst1[o + 2u] = val.z;
}

// Perceptual 3-channel guide colour from scene-linear Rec.2020 (`masks::refine_guide`).
fn refine_guide(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    return sqrt(x / (x + vec3<f32>(0.5)));
}

// Pre-blur products. P[1] = 0: g is linear RGB, p is alpha -> dst0 = guide I, dst1 = I * alpha.
// P[1] = 1: g is guide I -> dst0 = I * I (diagonal), dst1 = (I.x*I.y, I.x*I.z, I.y*I.z) (off-diagonal).
@compute @workgroup_size(256)
fn cguided_pre(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(gid, nw);
    if (i >= pu(0u)) {
        return;
    }
    if (pu(1u) == 0u) {
        let gi = refine_guide(ld3_g(i));
        st3_0(i, gi);
        st3_1(i, gi * p[i]);
    } else {
        let gi = ld3_g(i);
        st3_0(i, gi * gi);
        st3_1(i, vec3<f32>(gi.x * gi.y, gi.x * gi.z, gi.y * gi.z));
    }
}

// How far Refine Edges may move the alpha in a window (`masks::refine_reach`): where it straddles the mask's edge
// and the photo has an edge to follow.
fn refine_reach(m_p: f32, v: f32, eps: f32) -> f32 {
    let o = 1.0 - abs(2.0 * m_p - 1.0);
    let spread = max(v, 0.0);
    return clamp(o * o * smoothstep(0.02, 0.3, spread / (spread + eps)), 0.0, 1.0);
}

// Solve the 3×3 colour guided-filter linear system `(Σ + eps·I) a = cov(I, p)`, `b = mp - dot(a, mi)`.
// Inputs: g = mi (3), p = mp (1), u = mip (3), v = mii_d (3), w = mii_o (3); P[1] = eps.
// Outputs: dst0 = a (3), dst1 = interleaved (b, reach) (2).
@compute @workgroup_size(256)
fn cguided_ab(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(gid, nw);
    if (i >= pu(0u)) {
        return;
    }
    let eps = pf(1u);
    let m = ld3_g(i);
    let m_p = p[i];
    let cov = ld3_u(i) - m * m_p;
    let d = ld3_v(i);
    let o = ld3_w(i);
    let s00 = max(d.x - m.x * m.x, 0.0) + eps;
    let s11 = max(d.y - m.y * m.y, 0.0) + eps;
    let s22 = max(d.z - m.z * m.z, 0.0) + eps;
    let s01 = o.x - m.x * m.y;
    let s02 = o.y - m.x * m.z;
    let s12 = o.z - m.y * m.z;
    let c00 = s11 * s22 - s12 * s12;
    let c01 = s12 * s02 - s01 * s22;
    let c02 = s01 * s12 - s11 * s02;
    let c11 = s00 * s22 - s02 * s02;
    let c12 = s01 * s02 - s00 * s12;
    let c22 = s00 * s11 - s01 * s01;
    let det = s00 * c00 + s01 * c01 + s02 * c02;
    var k = vec3<f32>(0.0);
    if (det > 1e-12) {
        let inv = 1.0 / det;
        k = vec3<f32>(
            (c00 * cov.x + c01 * cov.y + c02 * cov.z) * inv,
            (c01 * cov.x + c11 * cov.y + c12 * cov.z) * inv,
            (c02 * cov.x + c12 * cov.y + c22 * cov.z) * inv,
        );
    }
    st3_0(i, k);
    dst1[2u * i] = m_p - dot(k, m);
    dst1[2u * i + 1u] = refine_reach(m_p, (s00 + s11 + s22) / 3.0 - eps, eps);
}

// Apply `q = clamp(dot(ma, I) + mb, 0, 1)`, moved from `p` only as far as `masks::refine_moves` says from the windows'
// reach `mr` and the alpha blurred over `masks::refine_band`, then blended with `p` by `P[1] = mix`.
// Inputs: g = guide I (3), p = alpha (1), u = ma (3), v = interleaved (mb, mr) (2), w = blurred alpha (1); Output: dst0 (1).
@compute @workgroup_size(256)
fn cguided_apply(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(gid, nw);
    if (i >= pu(0u)) {
        return;
    }
    let old = p[i];
    // (`masks::refine_moves`)
    let near = 1.0 - abs(2.0 * w[i] - 1.0);
    let moves = clamp(clamp(3.0 * v[2u * i + 1u], 0.0, 1.0) * near, 0.0, 1.0);
    let q = old + moves * (clamp(dot(ld3_u(i), ld3_g(i)) + v[2u * i], 0.0, 1.0) - old);
    let mix = pf(1u);
    if (mix >= 1.0) {
        dst0[i] = q;
    } else {
        dst0[i] = old + (q - old) * mix;
    }
}
