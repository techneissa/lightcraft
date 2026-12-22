// Handing a finished render to the window without a readback (`render::present`).
// Bindings: px (packed RGBA8 output), dst (packed RGBA8, padded rows), count (one atomic word).

// Pixels whose alpha is not 255: work that never ran (the readback's `unwritten`). P[0] = pixels.
@compute @workgroup_size(256)
fn unwritten(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>) {
    let i = lin_index(g, nw);
    if (i >= pu(0u)) {
        return;
    }
    if ((px[i] >> 24u) != 255u) {
        atomicAdd(&count[0], 1u);
    }
}

// Rows of P[0] pixels (P[1] rows) re-laid at a stride of P[2] pixels (texture copies take rows of a
// multiple of 256 bytes), with an optional per-channel 256-entry display TRC table when P[3] != 0
// (packed 4 u8s per word in P[4..68] for R, P[68..132] for G, P[132..196] for B).
@compute @workgroup_size(16, 16)
fn pad_rows(@builtin(global_invocation_id) g: vec3<u32>) {
    if (g.x >= pu(0u) || g.y >= pu(1u)) {
        return;
    }
    var p = px[g.y * pu(0u) + g.x];
    if (pu(3u) != 0u) {
        let r = p & 255u;
        let gg = (p >> 8u) & 255u;
        let b = (p >> 16u) & 255u;
        let rr = (pu(4u + (r >> 2u)) >> ((r & 3u) * 8u)) & 255u;
        let g2 = (pu(68u + (gg >> 2u)) >> ((gg & 3u) * 8u)) & 255u;
        let bb = (pu(132u + (b >> 2u)) >> ((b & 3u) * 8u)) & 255u;
        p = rr | (g2 << 8u) | (bb << 16u) | (p & 0xff000000u);
    }
    dst[g.y * pu(2u) + g.x] = p;
}
