// The fork's own functions of the mask kernels, put before `mask.wgsl`: positions through a warp, and brush strokes.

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
