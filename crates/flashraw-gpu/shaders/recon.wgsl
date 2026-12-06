// Highlight reconstruction: the CPU `ClipField::apply` (`crates/flashraw/src/highlights.rs`),
// statement for statement. The field (clipped cells, saturation levels, colour ratios) is
// built by the CPU from the sensor data; only its use per developed pixel runs here.
//
// `lut[rc_off_clip..]` holds one byte per cell, four to a word: bit c set when channel c has
// a clipped sample here or next door, and, shifted by 4, here. `tab[rc_off_ratio..]` holds
// the three ratio grids (rc_rw x rc_rh each) of the pairs (R,G), (B,G), (R,B); bit p of
// rc_pairs says whether grid p exists.

const RC_NEAR: f32 = 0.75;
const RC_NEXT_DOOR: f32 = 0.97;
const RC_CONTRADICTION: f32 = 0.5;
const RC_AGREEMENT: f32 = 0.7;
const RC_HEADROOM: f32 = 2.0;

fn rc_grid(pair: u32, gx: f32, gy: f32) -> f32 {
    let w = P.rc_rw;
    let h = P.rc_rh;
    let x = clamp(gx, 0.0, f32(w - 1u));
    let y = clamp(gy, 0.0, f32(h - 1u));
    let x0 = u32(x);
    let y0 = u32(y);
    let x1 = min(x0 + 1u, w - 1u);
    let y1 = min(y0 + 1u, h - 1u);
    let fx = x - f32(x0);
    let fy = y - f32(y0);
    let base = P.rc_off_ratio + pair * w * h;
    let a = tab[base + y0 * w + x0];
    let b = tab[base + y0 * w + x1];
    let c = tab[base + y1 * w + x0];
    let d = tab[base + y1 * w + x1];
    let top = a + (b - a) * fx;
    let bottom = c + (d - c) * fx;
    return top + (bottom - top) * fy;
}

// log(k / j) around the pixel as (found, value), from whichever way round the pair was
// collected.
fn rc_around(k: u32, j: u32, gx: f32, gy: f32) -> vec2<f32> {
    // (R,G) = pair 0, (B,G) = pair 1, (R,B) = pair 2.
    var pair = 0u;
    var sign = 1.0;
    if (k == 0u && j == 1u) {
        pair = 0u;
    } else if (k == 1u && j == 0u) {
        pair = 0u;
        sign = -1.0;
    } else if (k == 2u && j == 1u) {
        pair = 1u;
    } else if (k == 1u && j == 2u) {
        pair = 1u;
        sign = -1.0;
    } else if (k == 0u && j == 2u) {
        pair = 2u;
    } else {
        pair = 2u;
        sign = -1.0;
    }
    if (((P.rc_pairs >> pair) & 1u) == 0u) {
        return vec2<f32>(0.0, 0.0);
    }
    return vec2<f32>(1.0, sign * rc_grid(pair, gx, gy));
}

fn rc_doubt(miss: f32) -> f32 {
    let m = miss / RC_AGREEMENT;
    return exp(-(m * m));
}

// The demosaiced camera values (not white balanced) of the pixel at frame (x, y), with its
// clipped channels rebuilt.
fn reconstruct(cam_in: vec3<f32>, x: u32, y: u32) -> vec3<f32> {
    if (P.rc_w == 0u) {
        return cam_in;
    }
    let cx = min(x / P.rc_cell, P.rc_w - 1u);
    let cy = min(y / P.rc_cell, P.rc_h - 1u);
    let i = cy * P.rc_w + cx;
    let bits = (lut[P.rc_off_clip + (i >> 2u)] >> ((i & 3u) * 8u)) & 0xffu;
    if (bits == 0u) {
        return cam_in;
    }
    var cam = array<f32, 3>(cam_in.x, cam_in.y, cam_in.z);
    var level = array<f32, 3>(P.rc_level.x, P.rc_level.y, P.rc_level.z);
    var wb = array<f32, 3>(P.rc_wb.x, P.rc_wb.y, P.rc_wb.z);
    var clipped = array<bool, 3>(false, false, false);
    var source = array<bool, 3>(false, false, false);
    var balanced = array<f32, 3>(0.0, 0.0, 0.0);
    var any = false;
    for (var k = 0u; k < 3u; k++) {
        var at = RC_NEXT_DOOR;
        if ((bits & (16u << k)) != 0u) {
            at = RC_NEAR;
        }
        clipped[k] = (bits & (1u << k)) != 0u && cam[k] >= at * level[k];
        any = any || clipped[k];
        source[k] = !clipped[k] && cam[k] > 0.0;
        balanced[k] = cam[k] * wb[k];
    }
    if (!any) {
        return cam_in;
    }
    let scale = 1.0 / f32(P.rc_block * P.rc_cell);
    let gx = (f32(x) + 0.5) * scale - 0.5;
    let gy = (f32(y) + 0.5) * scale - 0.5;
    var out = balanced;
    var unknown = false;
    var least = 1.0;
    for (var k = 0u; k < 3u; k++) {
        if (!clipped[k]) {
            continue;
        }
        var sum = 0.0;
        var n = 0.0;
        for (var j = 0u; j < 3u; j++) {
            if (j != k && source[j]) {
                let r = rc_around(k, j, gx, gy);
                if (r.x != 0.0) {
                    sum += log(max(balanced[j], 1e-6)) + r.y;
                    n += 1.0;
                }
            }
        }
        if (n == 0.0) {
            unknown = true;
            continue;
        }
        var predicted = sum / n;
        let clipped_value = log(max(balanced[k], 1e-6));
        var trust = rc_doubt(max(clipped_value - predicted - RC_CONTRADICTION, 0.0));
        let a = (k + 1u) % 3u;
        let b = (k + 2u) % 3u;
        if (source[a] && source[b]) {
            let expected = rc_around(a, b, gx, gy);
            if (expected.x != 0.0) {
                let miss = (log(max(balanced[a], 1e-6)) - log(max(balanced[b], 1e-6))) - expected.y;
                let agreement = rc_doubt(miss);
                predicted = clipped_value + (predicted - clipped_value) * agreement;
                trust *= agreement;
            }
        }
        out[k] = clamp(exp(predicted), balanced[k], max(balanced[k], 1e-6) * RC_HEADROOM);
        least = min(least, trust);
    }
    var before = out;
    for (var k = 0u; k < 3u; k++) {
        if (!clipped[k] || unknown) {
            continue;
        }
        for (var j = 0u; j < 3u; j++) {
            if (j != k && clipped[j]) {
                let r = rc_around(k, j, gx, gy);
                if (r.x != 0.0) {
                    let bound = exp(log(max(before[j], 1e-6)) + r.y);
                    out[k] = max(out[k], min(bound, max(balanced[k], 1e-6) * RC_HEADROOM));
                }
            }
        }
    }
    let top = max(max(out[0], out[1]), out[2]);
    let exposed = top > 1.0 && ((clipped[0] && out[0] < top) || (clipped[1] && out[1] < top) || (clipped[2] && out[2] < top));
    var believed = 1.0;
    if (exposed) {
        believed = clamp((least - 0.1) / 0.4, 0.0, 1.0);
    }
    if (believed < 1.0) {
        for (var k = 0u; k < 3u; k++) {
            let plain = min(balanced[k], 1.0);
            out[k] = plain + (out[k] - plain) * believed;
        }
    }
    if (unknown) {
        let m = max(max(out[0], out[1]), out[2]);
        out = array<f32, 3>(m, m, m);
    }
    for (var k = 0u; k < 3u; k++) {
        if (out[k] != balanced[k]) {
            cam[k] = out[k] / max(wb[k], 1e-6);
        }
    }
    return vec3<f32>(cam[0], cam[1], cam[2]);
}
