// Lens correction (CPU reference: `flashraw::lens`, the streamed renderer). This module is
// `common.wgsl` + `develop.wgsl` + this file: the output goes through `finish_balanced`.
//
// `src` holds the demosaiced camera image as f32 RGB, white balanced and not yet clipped
// above its balance (the CPU samples the unbalanced image; resampling is linear, so the
// result is the same). Source positions come from a compact grid (one node every `cell`
// output pixels and channel), vignetting from tables over the squared radius: nothing here
// is of the size of the image but the two images themselves.

struct LensGain {
    // xy: optical centre (active-area pixels), z: pixel aspect, w: table entries per
    // squared pixel distance.
    place: vec4<f32>,
    offset: u32, // of the table in `gain_values`
    last: f32,   // largest table position read
    clip: u32,   // 1: clip to white after the gain (DNG opcodes)
    pad: u32,
}

struct LensParams {
    cam_w: u32,
    cam_h: u32,
    row0: u32,     // camera row of the first row bound at `src`
    src_word: u32, // word of that row's first sample inside the binding
    cell: u32,
    columns: u32,
    rows: u32,
    filter_kind: u32, // 0 bilinear, 1 bicubic (Catmull-Rom), 2 Lanczos-3
    area: vec4<f32>,  // xy: origin of the output in the active area, z: active pixels per output pixel
    shared_positions: u32, // 1: no aberration, the three channels sample the same places
    black_outside: u32,
    source_gains: u32,      // gains applied at source positions: the first entries
    destination_gains: u32, // then those applied at destination positions
    passthrough: u32,       // 1: store the corrected values as they are (applications' own images)
    pad0: u32,
    pad1: u32,
    pad2: u32,
    gains: array<LensGain, 4>,
}

@group(1) @binding(0) var<uniform> L: LensParams;
// Positions in the captured image (active-area pixels): red's nodes row by row, then
// green's, then blue's.
@group(1) @binding(1) var<storage, read> grid: array<vec2<f32>>;
@group(1) @binding(2) var<storage, read> gain_values: array<f32>;
// Pixels the source does not cover.
@group(1) @binding(3) var<storage, read_write> outside: atomic<u32>;

const MINIFICATION: f32 = 1.25;

fn node(c: u32, i: u32, j: u32) -> vec2<f32> {
    return grid[(c * L.rows + j) * L.columns + i];
}

// The source position of channel `c` for output position (x, y): the CPU
// `SamplingGrid::source` (interpolated along the column first, then the row).
fn position(c: u32, x: f32, y: f32) -> vec2<f32> {
    let cell = f32(L.cell);
    let u = max(x / cell, 0.0);
    let v = max(y / cell, 0.0);
    let i = min(u32(u), L.columns - 2u);
    let j = min(u32(v), L.rows - 2u);
    let fu = u - f32(i);
    let fv = v - f32(j);
    let a = node(c, i, j);
    let b = node(c, i + 1u, j);
    let left = a + (node(c, i, j + 1u) - a) * fv;
    let right = b + (node(c, i + 1u, j + 1u) - b) * fv;
    return left + (right - left) * fu;
}

// Camera image coordinates of an active-area position.
fn to_image(p: vec2<f32>) -> vec2<f32> {
    let step = L.area.z;
    return (p - vec2<f32>((step - 1.0) * 0.5)) * (1.0 / step);
}

fn camera(c: u32, col: i32, row: i32) -> f32 {
    let x = u32(clamp(col, 0, i32(L.cam_w) - 1));
    let y = u32(clamp(row, 0, i32(L.cam_h) - 1));
    return bitcast<f32>(src[L.src_word + ((y - L.row0) * L.cam_w + x) * 3u + c]);
}

fn lanczos(x: f32) -> f32 {
    if (abs(x) < 1e-4) {
        return 1.0;
    }
    let p = 3.14159265358979323846 * x;
    return 3.0 * sin(p) * sin(p / 3.0) / (p * p);
}

struct Filter {
    w: array<f32, 6>,
    first: i32, // offset of the first tap from the base sample
    taps: u32,
}

fn filter_at(f: f32) -> Filter {
    var out: Filter;
    if (L.filter_kind == 0u) {
        out.w[0] = 1.0 - f;
        out.w[1] = f;
        out.first = 0;
        out.taps = 2u;
    } else if (L.filter_kind == 1u) {
        let f2 = f * f;
        let f3 = f2 * f;
        out.w[0] = -0.5 * f3 + f2 - 0.5 * f;
        out.w[1] = 1.5 * f3 - 2.5 * f2 + 1.0;
        out.w[2] = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
        out.w[3] = 0.5 * f3 - 0.5 * f2;
        out.first = -1;
        out.taps = 4u;
    } else {
        var sum = 0.0;
        for (var i = 0; i < 6; i++) {
            let w = lanczos(f - f32(i - 2));
            out.w[i] = w;
            sum += w;
        }
        for (var i = 0; i < 6; i++) {
            out.w[i] = out.w[i] / sum;
        }
        out.first = -2;
        out.taps = 6u;
    }
    return out;
}

// All three channels at one image position, edges repeated.
fn sample3(p: vec2<f32>) -> vec3<f32> {
    let q = clamp(p, vec2<f32>(-4.0), vec2<f32>(f32(L.cam_w) + 4.0, f32(L.cam_h) + 4.0));
    let b = floor(q);
    let fx = filter_at(q.x - b.x);
    let fy = filter_at(q.y - b.y);
    let x0 = i32(b.x) + fx.first;
    let y0 = i32(b.y) + fy.first;
    var sum = vec3<f32>(0.0);
    for (var j = 0u; j < fy.taps; j++) {
        let row = y0 + i32(j);
        var line = vec3<f32>(0.0);
        for (var i = 0u; i < fx.taps; i++) {
            let col = x0 + i32(i);
            line += fx.w[i] * vec3<f32>(camera(0u, col, row), camera(1u, col, row), camera(2u, col, row));
        }
        sum += fy.w[j] * line;
    }
    return sum;
}

// One channel at one image position.
fn sample1(c: u32, p: vec2<f32>) -> f32 {
    let q = clamp(p, vec2<f32>(-4.0), vec2<f32>(f32(L.cam_w) + 4.0, f32(L.cam_h) + 4.0));
    let b = floor(q);
    let fx = filter_at(q.x - b.x);
    let fy = filter_at(q.y - b.y);
    let x0 = i32(b.x) + fx.first;
    let y0 = i32(b.y) + fy.first;
    var sum = 0.0;
    for (var j = 0u; j < fy.taps; j++) {
        var line = 0.0;
        for (var i = 0u; i < fx.taps; i++) {
            line += fx.w[i] * camera(c, x0 + i32(i), y0 + i32(j));
        }
        sum += fy.w[j] * line;
    }
    return sum;
}

// Gain `g` applied to channel `c` (balanced) at the active-area position `at`.
fn gained(g: u32, v: f32, c: u32, at: vec2<f32>) -> f32 {
    let place = L.gains[g].place;
    let dx = at.x - place.x;
    let dy = (at.y - place.y) * place.z;
    let u = min((dx * dx + dy * dy) * place.w, L.gains[g].last);
    let i = u32(u);
    let a = gain_values[L.gains[g].offset + i];
    let b = gain_values[L.gains[g].offset + i + 1u];
    let out = v * (a + (b - a) * (u - f32(i)));
    if (L.gains[g].clip != 0u) {
        // White is at the balance multiplier in these units.
        return min(out, P.wb[c]);
    }
    return out;
}

@compute @workgroup_size(16, 16)
fn lens(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dx = gid.x;
    let dy = P.band_y + gid.y;
    if (dx >= P.dev_w || dy >= P.band_end) {
        return;
    }
    let x = f32(dx);
    let y = f32(dy);
    let step = L.area.z;
    let destination = L.area.xy + vec2<f32>(x, y) * step + vec2<f32>((step - 1.0) * 0.5);
    let red = position(0u, x, y);
    let green = position(1u, x, y);
    let blue = position(2u, x, y);
    let r = to_image(red);
    let g = to_image(green);
    let b = to_image(blue);
    let lo = vec2<f32>(-0.5);
    let hi = vec2<f32>(f32(L.cam_w) - 0.5, f32(L.cam_h) - 0.5);
    let covered = all(r >= lo) && all(r <= hi) && all(g >= lo) && all(g <= hi) && all(b >= lo) && all(b <= hi);

    // Per cell of the grid: where the mapping shrinks by more than a quarter, average four
    // positions.
    let cx = f32((dx / L.cell) * L.cell);
    let at = position(1u, cx, y);
    let right = position(1u, cx + 1.0, y) - at;
    let down = position(1u, cx, y + 1.0) - at;
    let four = max(length(right), length(down)) > step * MINIFICATION;

    var measured: vec3<f32>;
    if (four) {
        var sum = vec3<f32>(0.0);
        for (var k = 0u; k < 4u; k++) {
            let ox = x + select(-0.25, 0.25, (k & 1u) != 0u);
            let oy = y + select(-0.25, 0.25, (k & 2u) != 0u);
            sum += vec3<f32>(
                sample1(0u, to_image(position(0u, ox, oy))),
                sample1(1u, to_image(position(1u, ox, oy))),
                sample1(2u, to_image(position(2u, ox, oy))),
            );
        }
        measured = sum * 0.25;
    } else if (L.shared_positions != 0u) {
        measured = sample3(g);
    } else {
        measured = vec3<f32>(sample1(0u, r), sample1(1u, g), sample1(2u, b));
    }

    var corrected = measured;
    for (var n = 0u; n < L.source_gains; n++) {
        corrected = vec3<f32>(
            gained(n, corrected.x, 0u, red),
            gained(n, corrected.y, 1u, green),
            gained(n, corrected.z, 2u, blue),
        );
    }
    for (var n = L.source_gains; n < L.source_gains + L.destination_gains; n++) {
        corrected = vec3<f32>(
            gained(n, corrected.x, 0u, destination),
            gained(n, corrected.y, 1u, destination),
            gained(n, corrected.z, 2u, destination),
        );
    }
    if (!covered) {
        atomicAdd(&outside, 1u);
        if (L.black_outside != 0u) {
            corrected = vec3<f32>(0.0);
            measured = vec3<f32>(0.0);
        }
    }
    if (L.passthrough != 0u) {
        store_rgb(corrected.x, corrected.y, corrected.z, dx, dy);
        return;
    }
    // The highlight handling judges the values as measured, without the vignetting gain.
    finish_measured(corrected, measured, dx, dy);
}
