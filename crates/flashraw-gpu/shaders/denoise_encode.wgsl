// The output of the noise reduction (`denoise.wgsl`): Y, B - Y and R - Y back to linear RGB
// (`flashraw::denoise::merge`), then the tone, encoding and orientation of the develop kernels
// (`store_rgb`). This module is `common.wgsl` + `develop.wgsl` + this file; a dispatch covers the
// developed rows [band_y, band_end) and bind group 1 holds the chunks of the three planes with
// those rows.

struct EncParams {
    y_first: u32, // plane row of the first stored row of each plane binding
    u_first: u32,
    v_first: u32,
    w: u32,       // plane width
    gain: u32,    // 1: apply the gain table map (`flashraw::gain_map`) before levels and tone
    gain_nv: u32, // tables vertically and horizontally, entries per table
    gain_nh: u32,
    gain_nn: u32,
    gain_origin: vec2<f32>, // developed pixel (0, 0) in table units (h, v)
    gain_step: vec2<f32>,   // per developed pixel
    gain_gamma: f32,
    gain_exposure: f32,
    gain_off: u32,          // word offset of the gains in `tab`
    gain_w4: f32,           // MapInputWeights[4] (max)
    gain_w: vec4<f32>,      // MapInputWeights[0..4] (R, G, B, min)
}

@group(1) @binding(0) var<uniform> EQ: EncParams;
@group(1) @binding(1) var<storage, read> PY: array<f32>;
@group(1) @binding(2) var<storage, read> PU: array<f32>;
@group(1) @binding(3) var<storage, read> PV: array<f32>;

const DN_KR: f32 = 0.2126;
const DN_KG: f32 = 0.7152;
const DN_KB: f32 = 0.0722;

// Table `row`, `col` at the fractional entry `at` (in [0, gain_nn - 1]).
fn gain_entry(row: u32, col: u32, at: f32) -> f32 {
    let i = u32(at);
    let r = at - f32(i);
    let base = EQ.gain_off + (row * EQ.gain_nh + col) * EQ.gain_nn + i;
    let a = tab[base];
    if (r > 0.0) {
        return a + (tab[base + 1u] - a) * r;
    }
    return a;
}

// The two tables around position `t` (table units) of `n`, and the weight of the second.
fn gain_cell(t: f32, n: u32) -> vec3<f32> {
    if (n <= 1u) {
        return vec3<f32>(0.0);
    }
    let c = clamp(t, 0.0, f32(n - 1u));
    let i = min(u32(c), n - 2u);
    return vec3<f32>(f32(i), f32(i + 1u), c - f32(i));
}

// The gain of developed pixel (dx, dy) with linear output RGB `p`
// (`flashraw_core::GainTableMap`): the table input from linear ProPhoto after the baseline
// exposure, tables bilinear in position and linear in their entries.
fn gain_of(p: vec3<f32>, dx: u32, dy: u32) -> f32 {
    let c = vec3<f32>(dot(P.tm0.xyz, p), dot(P.tm1.xyz, p), dot(P.tm2.xyz, p)) * EQ.gain_exposure;
    let lo = min(min(c.x, c.y), c.z);
    let hi = max(max(c.x, c.y), c.z);
    var s = dot(EQ.gain_w.xyz, c) + EQ.gain_w.w * lo + EQ.gain_w4 * hi;
    if (s > 0.0) {
        s = min(s, 1.0);
        if (EQ.gain_gamma != 1.0) {
            s = pow(s, EQ.gain_gamma);
        }
    } else {
        s = 0.0;
    }
    let at = clamp(s * f32(EQ.gain_nn), 0.0, f32(EQ.gain_nn - 1u));
    let h = gain_cell(EQ.gain_origin.x + EQ.gain_step.x * f32(dx), EQ.gain_nh);
    let v = gain_cell(EQ.gain_origin.y + EQ.gain_step.y * f32(dy), EQ.gain_nv);
    let h0 = u32(h.x);
    let h1 = u32(h.y);
    let a = gain_entry(u32(v.x), h0, at);
    let top = a + (gain_entry(u32(v.x), h1, at) - a) * h.z;
    if (v.z == 0.0) {
        return top;
    }
    let b = gain_entry(u32(v.y), h0, at);
    let bottom = b + (gain_entry(u32(v.y), h1, at) - b) * h.z;
    return top + (bottom - top) * v.z;
}

@compute @workgroup_size(16, 16)
fn denoise_encode(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dx = gid.x;
    let dy = P.band_y + gid.y;
    if (dx >= P.dev_w || dy >= P.band_end) {
        return;
    }
    let y = PY[(dy - EQ.y_first) * EQ.w + dx];
    let u = PU[(dy - EQ.u_first) * EQ.w + dx];
    let v = PV[(dy - EQ.v_first) * EQ.w + dx];
    let r = v + y;
    let b = u + y;
    var rgb = vec3<f32>(r, (y - DN_KR * r - DN_KB * b) / DN_KG, b);
    if (EQ.gain != 0u) {
        rgb = rgb * gain_of(rgb, dx, dy);
    }
    if (P.levels.z != 0.0) {
        rgb = rgb * P.levels.x - vec3<f32>(P.levels.y);
    }
    store_rgb(rgb.x, rgb.y, rgb.z, dx, dy);
}
