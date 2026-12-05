//! Applying a DNG gain table map ([`GainTableMap`]) to developed pixels: part of
//! [`crate::Tone::Standard`] (and of a camera profile's rendering), after the baseline
//! exposure and before the tone curve, as the DNG specification orders it.
//!
//! The map is placed on the active area with pixel centres: the pixel in column `x` of an
//! active area `W` wide is at `(x + 0.5) / W`. Its table input is read from the pixel in
//! linear ProPhoto RGB (RIMM) after the baseline exposure; the gain multiplies the pixel, which
//! may then exceed white (the tone curve brings it back). The `exposure`, `black_point` and
//! `white_point` options are the caller's adjustments, so they come after the gain.

use crate::color::{ColorSpace, Mat, inv, mul};
use crate::process::{Developed, Levels};
use flashraw_core::{GainTableMap, Rect};

/// A cell of the map along one axis: the two tables and the weight of the second.
type Cell = (u32, u32, f32);

/// Linear output RGB (reached from linear sRGB by `out_from_srgb`) to linear ProPhoto.
fn to_prophoto(out_from_srgb: &Mat) -> [[f32; 3]; 3] {
    let m: Mat = mul(&ColorSpace::ProPhoto.matrix_from_srgb(), &inv(out_from_srgb));
    m.map(|r| r.map(|v| v as f32))
}

/// The gain map of one developed frame.
#[derive(Debug, Clone)]
pub(crate) struct GainPlacement {
    map: GainTableMap,
    /// `2^BaselineExposure`.
    exposure: f32,
    /// Columns of the developed frame.
    cols: Vec<Cell>,
    /// Position of developed row 0 and the step between rows, as fractions of the active area.
    v0: f64,
    dv: f64,
    /// Position of developed column 0 and the step between columns (the GPU kernels use them).
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    u0: f64,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    du: f64,
}

impl GainPlacement {
    /// The map over a developed frame of `width` columns whose pixel `(x, y)` is centred on the
    /// sensor-buffer point `(first.0 + step * x, first.1 + step * y)` (in pixel edges: the
    /// centre of the sensor pixel in column `c` is `c + 0.5`). `active` is the active area in
    /// the same coordinates and `baseline_exposure` is in stops.
    pub fn new(
        map: &GainTableMap,
        baseline_exposure: f64,
        active: Rect,
        first: (f64, f64),
        step: f64,
        width: u32,
    ) -> Self {
        let ev = if baseline_exposure.is_finite() { baseline_exposure.clamp(-8.0, 8.0) } else { 0.0 };
        let (aw, ah) = (active.width.max(1) as f64, active.height.max(1) as f64);
        let (u0, du) = ((first.0 - active.x as f64) / aw, step / aw);
        let (v0, dv) = ((first.1 - active.y as f64) / ah, step / ah);
        let cols = (0..width)
            .map(|x| GainTableMap::cell(u0 + du * x as f64, map.origin_h, map.spacing_h, map.points_h))
            .collect();
        // The gains are shared (an `Arc`): cloning the map copies a few numbers.
        GainPlacement { map: map.clone(), exposure: 2f64.powf(ev) as f32, cols, v0, dv, u0, du }
    }

    /// The vertical cell of developed row `y`.
    #[inline]
    pub fn row(&self, y: usize) -> Cell {
        let m = &self.map;
        GainTableMap::cell(self.v0 + self.dv * y as f64, m.origin_v, m.spacing_v, m.points_v)
    }

    /// The gain of the pixel in column `x` of the row with cell `row`, whose linear ProPhoto
    /// value before the baseline exposure is `pp`.
    #[inline]
    pub fn gain(&self, row: Cell, x: usize, pp: [f32; 3]) -> f32 {
        let c = pp.map(|v| v * self.exposure);
        self.map.gain_in(row, self.cols[x], self.map.table_input(c))
    }

    /// `2^BaselineExposure`.
    pub fn exposure(&self) -> f32 {
        self.exposure
    }

    /// The same placement for the GPU kernels, for output reached from linear sRGB by
    /// `out_from_srgb`.
    #[cfg(feature = "gpu")]
    pub fn gpu(&self, out_from_srgb: &Mat) -> flashraw_gpu::GpuGainMap<'_> {
        let m = &self.map;
        // Position in table units: `origin + step * pixel`, clamped by the kernel.
        let axis = |p0: f64, dp: f64, origin: f64, spacing: f64, points: u32| {
            if points <= 1 { (0.0, 0.0) } else { (((p0 - origin) / spacing) as f32, (dp / spacing) as f32) }
        };
        let (h0, dh) = axis(self.u0, self.du, m.origin_h, m.spacing_h, m.points_h);
        let (v0, dv) = axis(self.v0, self.dv, m.origin_v, m.spacing_v, m.points_v);
        flashraw_gpu::GpuGainMap {
            gains: &m.gains,
            points: [m.points_v, m.points_h, m.points_n],
            input_weights: m.input_weights,
            gamma: m.gamma,
            to_prophoto: to_prophoto(out_from_srgb),
            exposure: self.exposure,
            origin: [h0, v0],
            step: [dh, dv],
        }
    }
}

/// The gain pass of the standard tone on developed rows in linear output RGB: each pixel times
/// its gain, then the exposure / black / white points.
#[derive(Debug, Clone)]
pub struct GainRows {
    placement: GainPlacement,
    /// Linear output RGB to linear ProPhoto.
    to_pp: [[f32; 3]; 3],
    levels: Option<Levels>,
}

impl GainRows {
    /// The pass for output reached from linear sRGB by `out_from_srgb`.
    pub(crate) fn new(placement: GainPlacement, out_from_srgb: &Mat, levels: Option<Levels>) -> Self {
        GainRows { placement, to_pp: to_prophoto(out_from_srgb), levels }
    }

    /// The interleaved RGB pixels of developed row `y` from column `x0`, in place.
    pub(crate) fn apply(&self, y: usize, x0: usize, pixels: &mut [f32]) {
        let count = pixels.len() / 3;
        if count == 0 {
            return;
        }
        let place = &self.placement;
        let map = &place.map;
        let n = map.points_n as usize;
        let cols = &place.cols[x0..x0 + count];
        // The tables around the row, blended into one row of tables, for the columns this run
        // uses (the cells grow with the column): four reads per pixel instead of eight.
        let (first, last) = (cols[0].0 as usize, cols[count - 1].1 as usize);
        let (v0, v1, fv) = place.row(y);
        let stride = map.points_h as usize * n;
        let part = |v: u32| &map.gains[v as usize * stride + first * n..v as usize * stride + (last + 1) * n];
        let tables: Vec<f32> = part(v0).iter().zip(part(v1)).map(|(&a, &b)| a + (b - a) * fv).collect();
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU supports AVX2 (checked above).
            return unsafe { self.blocks_avx2(&tables, first, cols, pixels) };
        }
        self.blocks(&tables, first, cols, pixels)
    }

    /// [`GainRows::blocks`] compiled for AVX2 (no FMA: the same results).
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2")]
    unsafe fn blocks_avx2(&self, tables: &[f32], first: usize, cols: &[Cell], pixels: &mut [f32]) {
        self.blocks(tables, first, cols, pixels)
    }

    /// The pixels in blocks: their table indices (a loop that vectorises), the lookups, then
    /// the products.
    #[inline(always)]
    fn blocks(&self, tables: &[f32], first: usize, cols: &[Cell], pixels: &mut [f32]) {
        const BLOCK: usize = 64;
        let map = &self.placement.map;
        let (m, exposure) = (&self.to_pp, self.placement.exposure);
        let n = map.points_n as usize;
        let (scale, top) = (n as f32, (n - 1) as f32);
        let w = map.input_weights;
        let (mut at, mut gain) = ([0f32; BLOCK], [0f32; BLOCK]);
        for (block, cols) in pixels.chunks_mut(BLOCK * 3).zip(cols.chunks(BLOCK)) {
            let len = cols.len();
            let (at, gain) = (&mut at[..len], &mut gain[..len]);
            for (at, p) in at.iter_mut().zip(block.chunks_exact(3)) {
                let c = [0, 1, 2].map(|k| (m[k][0] * p[0] + m[k][1] * p[1] + m[k][2] * p[2]) * exposure);
                let (lo, hi) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
                let s = w[0] * c[0] + w[1] * c[1] + w[2] * c[2] + w[3] * lo + w[4] * hi;
                // As `GainTableMap::table_input` (NaN becomes 0).
                *at = if s > 0.0 { if s < 1.0 { s } else { 1.0 } } else { 0.0 };
            }
            if map.gamma != 1.0 {
                at.iter_mut().for_each(|s| *s = s.powf(map.gamma));
            }
            for s in at.iter_mut() {
                let v = *s * scale;
                *s = if v < top { v } else { top };
            }
            for ((g, &at), cell) in gain.iter_mut().zip(at.iter()).zip(cols) {
                let i = at as usize;
                let (i, j) = (i.min(n - 1), (i + 1).min(n - 1));
                let r = at - i as f32;
                let read = |col: u32| {
                    let t = &tables[(col as usize - first) * n..][..n];
                    t[i] + (t[j] - t[i]) * r
                };
                let a = read(cell.0);
                *g = a + (read(cell.1) - a) * cell.2;
            }
            match self.levels {
                Some(l) => {
                    for (p, &g) in block.chunks_exact_mut(3).zip(gain.iter()) {
                        p.iter_mut().for_each(|v| *v = *v * g * l.scale - l.offset);
                    }
                }
                None => {
                    for (p, &g) in block.chunks_exact_mut(3).zip(gain.iter()) {
                        p.iter_mut().for_each(|v| *v *= g);
                    }
                }
            }
        }
    }

    /// A whole developed image (the paths that keep the linear image: noise reduction,
    /// profiles with lookup tables, staggered sensors).
    pub(crate) fn apply_image(&self, d: &mut Developed, parallel: bool) {
        let width = d.width as usize;
        flashraw_core::par::for_each_row_chunk(&mut d.rgb, width * 3, 8, parallel, |first, chunk| {
            for (i, line) in chunk.chunks_exact_mut(width * 3).enumerate() {
                self.apply(first + i, 0, line);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_pass_matches_the_per_pixel_gain() {
        let (v, h, n) = (3u32, 5u32, 17u32);
        let gains: Vec<f32> = (0..v * h * n).map(|i| 0.25 + ((i * 37) % 101) as f32 / 40.0).collect();
        let mut tag = Vec::new();
        tag.extend(v.to_le_bytes());
        tag.extend(h.to_le_bytes());
        for x in [0.45f64, 0.2, 0.05, 0.1] {
            tag.extend(x.to_le_bytes());
        }
        tag.extend(n.to_le_bytes());
        for w in [0.1f32, 0.5, 0.1, 0.1, 0.2] {
            tag.extend(w.to_le_bytes());
        }
        tag.extend(gains.iter().flat_map(|g| g.to_le_bytes()));
        let map = GainTableMap::parse(&tag, false, 1).unwrap();
        let (width, height) = (203usize, 40usize);
        let active = Rect { x: 4, y: 2, width: 200, height: 40 };
        let place = GainPlacement::new(&map, 0.5, active, (0.5, 0.5), 1.0, width as u32);
        let srgb = ColorSpace::Srgb.matrix_from_srgb();
        let rows = GainRows::new(place.clone(), &srgb, None);
        let to_pp = rows.to_pp;
        for y in [0, 1, 17, height - 1] {
            let px: Vec<f32> = (0..width * 3).map(|i| ((i * 29 + y * 7) % 997) as f32 / 800.0 - 0.05).collect();
            // Whole rows and pieces of them.
            for (x0, len) in [(0, width), (5, 130), (140, 63), (width - 1, 1)] {
                let mut got = px[x0 * 3..(x0 + len) * 3].to_vec();
                rows.apply(y, x0, &mut got);
                for (k, (out, p)) in got.chunks_exact(3).zip(px[x0 * 3..].chunks_exact(3)).enumerate() {
                    let pp = [0, 1, 2].map(|r| to_pp[r][0] * p[0] + to_pp[r][1] * p[1] + to_pp[r][2] * p[2]);
                    let g = place.gain(place.row(y), x0 + k, pp);
                    for c in 0..3 {
                        assert!((out[c] - p[c] * g).abs() < 1e-5, "row {y} column {} gain {g}", x0 + k);
                    }
                }
            }
        }
    }
}
