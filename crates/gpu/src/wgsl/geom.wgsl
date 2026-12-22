// Geometry (`lightcraft_pipeline::geometry::Frame::sample`): orientation, and the single bilinear
// resample through the crop/straighten/flip affine or the full lens + perspective warp.
// Bindings: src (rgb), dst (rgb).

// Clamp `(x, y)` in the full `w × h` image, then read from the cut `[ox..ox+cw) × [oy..oy+ch)` stored in `src`.
// Clamping against the full size first keeps boundary pixels and `tx/ty` weights bit-identical to a whole-image upload.
fn src_px_cut(w: u32, h: u32, x: i32, y: i32, ox: i32, oy: i32, cw: u32, ch: u32) -> vec3<f32> {
    let cx = clamp(x, 0, i32(w) - 1) - ox;
    let cy = clamp(y, 0, i32(h) - 1) - oy;
    let ux = u32(clamp(cx, 0, i32(cw) - 1));
    let uy = u32(clamp(cy, 0, i32(ch) - 1));
    let j = 3u * (uy * cw + ux);
    return vec3<f32>(src[j], src[j + 1u], src[j + 2u]);
}

// `Rgb32f::sample_bilinear` (pixel centres at +0.5, clamped edges) from a cut of `w × h`.
fn bilinear_cut(w: u32, h: u32, x: f32, y: f32, ox: i32, oy: i32, cw: u32, ch: u32) -> vec3<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let a = src_px_cut(w, h, ix, iy, ox, oy, cw, ch);
    let b = src_px_cut(w, h, ix + 1, iy, ox, oy, cw, ch);
    let c = src_px_cut(w, h, ix, iy + 1, ox, oy, cw, ch);
    let d = src_px_cut(w, h, ix + 1, iy + 1, ox, oy, cw, ch);
    let top = a + (b - a) * tx;
    let bot = c + (d - c) * tx;
    return top + (bot - top) * ty;
}

fn put(i: u32, v: vec3<f32>) {
    dst[3u * i] = v.x;
    dst[3u * i + 1u] = v.y;
    dst[3u * i + 2u] = v.z;
}

// Orientation: dst (ow × oh) pixel (x, y) = src pixel (P[4]·x + P[5]·y + P[6], P[7]·x + P[8]·y + P[9])
// (integers). P: sw, sh, ow, oh, map[6].
@compute @workgroup_size(16, 16)
fn orient(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = grid_pixel(id, pu(10u));
    let sw = pu(0u);
    let ow = pu(2u);
    let oh = pu(3u);
    if (g.x >= ow || g.y >= oh) {
        return;
    }
    let x = i32(g.x);
    let y = i32(g.y);
    let m = array<i32, 6>(bitcast<i32>(pu(4u)), bitcast<i32>(pu(5u)), bitcast<i32>(pu(6u)), bitcast<i32>(pu(7u)), bitcast<i32>(pu(8u)), bitcast<i32>(pu(9u)));
    let sx = u32(m[0] * x + m[1] * y + m[2]);
    let sy = u32(m[3] * x + m[4] * y + m[5]);
    let j = 3u * (sy * sw + sx);
    put(g.y * ow + g.x, vec3<f32>(src[j], src[j + 1u], src[j + 2u]));
}

// Bilinear resample through an affine (output px → base px). P: bw, bh, w, h, affine[6], ox, oy, cw, ch (the
// stored cut), x, y (the window's offset in the output the affine maps), then `Cx::grid`'s first row.
@compute @workgroup_size(16, 16)
fn sample_affine(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = grid_pixel(id, pu(16u));
    let w = pu(2u);
    let h = pu(3u);
    if (g.x >= w || g.y >= h) {
        return;
    }
    // (14, 15: the window's offset in the output the affine maps)
    let px = f32(g.x + pu(14u)) + 0.5;
    let py = f32(g.y + pu(15u)) + 0.5;
    let x = pf(4u) * px + pf(6u) * py + pf(8u);
    let y = pf(5u) * px + pf(7u) * py + pf(9u);
    put(g.y * w + g.x, bilinear_cut(pu(0u), pu(1u), x, y, i32(pu(10u)), i32(pu(11u)), pu(12u), pu(13u)));
}

// --- the lens / perspective warp (`lightcraft_pipeline::optics::Warp`), in oriented-source px.
// P layout (see `geom_warp_params`): 0 bw, 1 bh, 2 w, 3 h, 4..10 output → transformed affine,
// 10 sx, 11 sy, 12 W, 13 H, 14 persp?, 15..24 persp_inv, 24 k1, 25..28 ca, 28 lens_dist,
// 29 warp?, 30..48 warp planes (3 × 6), 48 warp centre x, 49 y, 50 warp radius, 51 vig_stops,
// 52 vig_power, 53 lens_vig, 54 vignette (0 off, 1 gain, 2 attenuation), 55..60 vignette k, 60 vignette centre x, 61 y,
// 62 vignette radius, 63 per-channel?, 64 gain?, 65 ox, 66 oy, 67 cw, 68 ch, 69 x, 70 y (the window's offset
// in the output 4..10 maps; `sample_warp` only)
const WP_N: u32 = 71u;

fn centre() -> vec2<f32> {
    return vec2<f32>(pf(12u) / 2.0, pf(13u) / 2.0);
}

fn to_corrected(p: vec2<f32>) -> vec2<f32> {
    if (pu(14u) == 0u) {
        return p;
    }
    let c = centre();
    let l = max(pf(12u), pf(13u)) / 2.0;
    let q = (p - c) / l;
    var wq = pf(21u) * q.x + pf(22u) * q.y + pf(23u);
    if (abs(wq) < 1e-30) {
        wq = 1e-30;
    }
    let x = (pf(15u) * q.x + pf(16u) * q.y + pf(17u)) / wq;
    let y = (pf(18u) * q.x + pf(19u) * q.y + pf(20u)) / wq;
    return c + vec2<f32>(x, y) * l;
}

fn embedded_warp(p: vec2<f32>, ch: u32) -> vec2<f32> {
    let w = pf(12u);
    let h = pf(13u);
    let cc = vec2<f32>(pf(48u) * w, pf(49u) * h);
    let m = max(pf(50u) * max(w, h), 1e-9);
    let o = 30u + 6u * min(ch, 2u);
    let d = (p - cc) / m;
    let r2 = d.x * d.x + d.y * d.y;
    let f = pf(o) + r2 * (pf(o + 1u) + r2 * (pf(o + 2u) + r2 * pf(o + 3u)));
    let kt0 = pf(o + 4u);
    let kt1 = pf(o + 5u);
    let sx = d.x * f + kt0 * 2.0 * d.x * d.y + kt1 * (r2 + 2.0 * d.x * d.x);
    let sy = d.y * f + kt1 * 2.0 * d.x * d.y + kt0 * (r2 + 2.0 * d.y * d.y);
    return cc + m * vec2<f32>(sx, sy);
}

fn corrected_to_source(p: vec2<f32>, ch: u32) -> vec2<f32> {
    let c = centre();
    let hd = max(sqrt(pf(12u) * pf(12u) + pf(13u) * pf(13u)) / 2.0, 1e-9);
    var q = p;
    let k1 = pf(24u);
    if (k1 != 0.0) {
        let d = q - c;
        let r2 = (d.x * d.x + d.y * d.y) / (hd * hd);
        q = c + d * (1.0 + k1 * r2);
    }
    let ld = pf(28u);
    if (ld != 0.0 && pu(29u) != 0u) {
        let s = embedded_warp(q, ch);
        q = q + (s - q) * ld;
    }
    let k = pf(25u + ch);
    if (k != 0.0) {
        q = c + (q - c) * (1.0 + k);
    }
    return q;
}

fn warp_gain(s: vec2<f32>) -> f32 {
    var g = 1.0;
    let stops = pf(51u);
    let w = pf(12u);
    let h = pf(13u);
    if (stops != 0.0) {
        let hd = max(sqrt(w * w + h * h) / 2.0, 1e-9);
        let r = min(length(s - centre()) / hd, 1.5);
        g *= exp2(stops * pow(r, pf(52u)));
    }
    let lv = pf(53u);
    if (lv != 0.0 && pu(54u) != 0u) {
        let cc = vec2<f32>(pf(60u) * w, pf(61u) * h);
        let m = max(pf(62u) * max(w, h), 1e-9);
        let d = s - cc;
        let r2 = (d.x * d.x + d.y * d.y) / (m * m);
        var vg = 1.0;
        var rp = r2;
        for (var k = 0u; k < 5u; k++) {
            vg += pf(55u + k) * rp;
            rp *= r2;
        }
        if (pu(54u) == 2u) {
            vg = 1.0 / max(0.05, vg); // EmbeddedVignette::MIN_ATTENUATION
        }
        g *= 1.0 + (vg - 1.0) * lv;
    }
    return g;
}

// Fork (`fork/retouch-reshape.md`): Face Reshape, `Warp::reshaped` (reference: `reshape::Field::source`). `field`
// is `Field::gpu_table` (the zeroed dummy without a reshape): source px `g` → the source px the reshaped photo shows.
fn field_u(i: u32) -> u32 {
    return bitcast<u32>(field[i]);
}

fn field_d(off: u32, nx: u32, i: u32, j: u32) -> vec2<f32> {
    let k = off + 2u * (j * nx + i);
    return vec2<f32>(field[k], field[k + 1u]);
}

fn reshaped(g: vec2<f32>) -> vec2<f32> {
    let n = field_u(0u);
    if (n == 0u) {
        return g;
    }
    let w = pf(12u);
    let h = pf(13u);
    let fs = vec2<f32>(field[1u], field[2u]);
    let start = g / vec2<f32>(w, h) * fs;
    var p = start;
    for (var i = 0u; i < n; i++) {
        let o = 3u + 6u * i;
        let cell = field[o + 2u];
        let nx = field_u(o + 3u);
        let ny = field_u(o + 4u);
        let off = field_u(o + 5u);
        let f = (p - vec2<f32>(field[o], field[o + 1u])) / cell;
        if (nx < 2u || ny < 2u || f.x < 0.0 || f.y < 0.0 || f.x >= f32(nx - 1u) || f.y >= f32(ny - 1u)) {
            continue;
        }
        let ix = u32(floor(f.x));
        let iy = u32(floor(f.y));
        let t = f - floor(f);
        let a = field_d(off, nx, ix, iy);
        let b = field_d(off, nx, ix + 1u, iy);
        let c = field_d(off, nx, ix, iy + 1u);
        let d = field_d(off, nx, ix + 1u, iy + 1u);
        let top = a + (b - a) * t.x;
        let bot = c + (d - c) * t.x;
        p = p + top + (bot - top) * t.y;
    }
    if (all(p == start)) {
        return g;
    }
    var q = p / fs * vec2<f32>(w, h);
    if (g.x >= 0.0 && g.y >= 0.0 && g.x <= w && g.y <= h) {
        q = clamp(q, vec2<f32>(0.0), vec2<f32>(w, h));
    }
    return q;
}

@compute @workgroup_size(16, 16)
fn sample_warp(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = grid_pixel(id, pu(WP_N));
    let w = pu(2u);
    let h = pu(3u);
    if (g.x >= w || g.y >= h) {
        return;
    }
    let bw = pu(0u);
    let bh = pu(1u);
    let px = f32(g.x + pu(69u)) + 0.5;
    let py = f32(g.y + pu(70u)) + 0.5;
    let t = vec2<f32>(pf(4u) * px + pf(6u) * py + pf(8u), pf(5u) * px + pf(7u) * py + pf(9u));
    let c = to_corrected(t);
    let s = corrected_to_source(c, 1u);
    let sx = pf(10u);
    let sy = pf(11u);
    // CPU reference coverage avoids an f32 rounding discontinuity at the edge.
    let word = g.y * ((w + 31u) / 32u) + g.x / 32u;
    if ((coverage[word] & (1u << (g.x % 32u))) == 0u) {
        put(g.y * w + g.x, vec3<f32>(BLANK_R, BLANK_G, BLANK_B));
        return;
    }
    let ox = i32(pu(65u));
    let oy = i32(pu(66u));
    let cw = pu(67u);
    let ch = pu(68u);
    let r = reshaped(s);
    var v = bilinear_cut(bw, bh, r.x * sx, r.y * sy, ox, oy, cw, ch);
    if (pu(63u) != 0u) {
        let qr = reshaped(corrected_to_source(c, 0u));
        v.x = bilinear_cut(bw, bh, qr.x * sx, qr.y * sy, ox, oy, cw, ch).x;
        let qb = reshaped(corrected_to_source(c, 2u));
        v.z = bilinear_cut(bw, bh, qb.x * sx, qb.y * sy, ox, oy, cw, ch).z;
    }
    if (pu(64u) != 0u) {
        v = v * warp_gain(r);
    }
    put(g.y * w + g.x, v);
}

// P: pixel count, has matrix, 3×3 row-major matrix, keep signed samples, first pixel.
// Each band is at most 16384 groups wide, so groups1 uses only X.
@compute @workgroup_size(256)
fn wb_k(@builtin(global_invocation_id) id: vec3<u32>) {
    if ((id.x & 255u) == 0u) {
        atomicAdd(&completed[0], 1u);
    }
    let i = id.x + pu(12u);
    if (i >= pu(0u)) {
        return;
    }
    let j = 3u * i;
    var c = vec3<f32>(src[j], src[j + 1u], src[j + 2u]);
    if (pu(1u) != 0u) {
        c = vec3<f32>(
            pf(2u) * c.x + pf(3u) * c.y + pf(4u) * c.z,
            pf(5u) * c.x + pf(6u) * c.y + pf(7u) * c.z,
            pf(8u) * c.x + pf(9u) * c.y + pf(10u) * c.z,
        );
    }
    // P[11]: signed samples are kept until after joint colour noise reduction.
    put(i, select(max(c, vec3<f32>(0.0)), c, pu(11u) != 0u));
}
