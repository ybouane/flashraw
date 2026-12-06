//! The geometric correction as a stream: bands of output rows, each demosaicing only the
//! camera rows it samples, resampled from planar rows and encoded straight into the output.
//!
//! No full-resolution camera or linear image exists at any point. [`super::engine`] holds the
//! scalar reference of the resampling; this renderer samples the same positions with the same
//! filters and gives the same pixels to within floating-point rounding (the sums run in
//! another order, in lanes the compiler turns into SSE, NEON or WebAssembly SIMD).

use super::Resampling;
use super::engine::{Area, Finish, Gain, GainTable, MINIFICATION, Post, SamplingGrid, weights};
use super::kernel;
use crate::Result;
use flashraw_core::par;
use std::sync::atomic::{AtomicU64, Ordering};

/// Output rows of one band: a strip of the demosaic ([`crate::process`], 64 rows) for every
/// thread, so that all of them have work, within bounds that keep the band's buffers small.
pub(crate) fn band_rows() -> usize {
    (64 * par::threads()).clamp(256, 1024)
}

/// Writes camera rows `a..b` into its third argument, each row as its red, then its green,
/// then its blue samples.
pub(crate) type Develop<'a> = dyn FnMut(usize, usize, &mut [f32]) -> Result<()> + 'a;

/// Rows `first..first + rows` of the camera image (`width` x `height` pixels, `step` active
/// pixels each). A row holds `width` samples of each channel in turn, so that the taps of a
/// filter are contiguous.
pub(crate) struct Window {
    pub width: usize,
    pub height: usize,
    pub step: f64,
    first: usize,
    rows: usize,
    data: Vec<f32>,
}

impl Window {
    pub fn new(width: usize, height: usize, step: f64) -> Self {
        Window { width, height, step, first: 0, rows: 0, data: Vec::new() }
    }

    /// Make rows `lo..hi` available. Rows already held are kept, so a stream of bands develops
    /// every row once.
    pub fn cover(&mut self, lo: usize, hi: usize, develop: &mut Develop<'_>) -> Result<()> {
        let stride = 3 * self.width;
        let hi = hi.min(self.height);
        let lo = lo.min(hi.saturating_sub(1));
        let end = self.first + self.rows;
        if lo < self.first || lo > end {
            // The mapping jumped back (or past everything held): start over.
            (self.first, self.rows) = (lo, 0);
        } else {
            let drop = lo - self.first;
            self.data.copy_within(drop * stride..self.rows * stride, 0);
            (self.first, self.rows) = (lo, self.rows - drop);
        }
        let from = self.first + self.rows;
        if hi <= from {
            return Ok(());
        }
        let len = (hi - self.first) * stride;
        if self.data.len() < len {
            // Room for the following bands too: growing would copy the rows.
            self.data.resize(len + len / 8, 0.0);
        }
        develop(from, hi, &mut self.data[self.rows * stride..len])?;
        self.rows = hi - self.first;
        Ok(())
    }

    /// Image coordinates of an active-area position.
    #[inline(always)]
    fn local(&self, p: f32) -> f32 {
        let step = self.step as f32;
        (p - (step - 1.0) * 0.5) * (1.0 / step)
    }

    /// One sample of channel `c` with an `N`-tap filter, the image's edges repeated.
    #[inline(always)]
    fn sample<const N: usize>(&self, c: usize, t: &Taps<N>) -> f32 {
        let (w, h) = (self.width as isize, self.height as isize);
        let (data, stride) = (&self.data[..], 3 * self.width);
        if t.x0 >= 0 && t.y0 >= 0 && t.x0 + N as isize <= w && t.y0 + N as isize <= h {
            if N == 4 {
                let start = (t.y0 as usize - self.first) * stride + c * self.width + t.x0 as usize;
                // The rows held cover the image rows the taps reach.
                assert!(start + 3 * stride + 4 <= self.rows * stride);
                let wx: &[f32; 4] = t.wx[..].try_into().expect("N is 4");
                let wy: &[f32; 4] = t.wy[..].try_into().expect("N is 4");
                // SAFETY: bounded by the assertion above.
                return unsafe { kernel::sum_4x4(data, start, stride, wx, wy) };
            }
            // Inside the image: rows of contiguous taps, summed down the columns first, which
            // is one vector operation per row.
            let mut at = (t.y0 as usize - self.first) * stride + c * self.width + t.x0 as usize;
            let mut columns = [0f32; N];
            for &ky in &t.wy {
                let row: &[f32; N] = data[at..at + N].try_into().expect("N taps");
                for (s, &v) in columns.iter_mut().zip(row) {
                    *s += ky * v;
                }
                at += stride;
            }
            let mut sum = 0.0;
            for (s, &kx) in columns.iter().zip(&t.wx) {
                sum += s * kx;
            }
            sum
        } else {
            let mut sum = 0.0;
            for (j, &ky) in t.wy.iter().enumerate() {
                let row = ((t.y0 + j as isize).clamp(0, h - 1) as usize - self.first) * stride + c * self.width;
                for (i, &kx) in t.wx.iter().enumerate() {
                    sum += ky * kx * data[row + (t.x0 + i as isize).clamp(0, w - 1) as usize];
                }
            }
            sum
        }
    }

    #[inline(always)]
    fn at(&self, c: usize, col: usize, row: usize) -> f32 {
        self.data[((row - self.first) * 3 + c) * self.width + col]
    }
}

/// The filter placed at one position.
#[derive(Clone, Copy)]
struct Taps<const N: usize> {
    x0: isize,
    y0: isize,
    wx: [f32; N],
    wy: [f32; N],
}

/// `floor` without a call into the maths library (which `f32::floor` is on x86-64 before
/// SSE4.1), for values far inside the range of `i32`.
#[inline(always)]
fn floor(v: f32) -> i32 {
    let t = v as i32;
    t - i32::from(t as f32 > v)
}

impl<const N: usize> Taps<N> {
    #[inline(always)]
    fn new(win: &Window, [x, y]: [f32; 2], kind: Resampling) -> Self {
        let x = x.clamp(-4.0, win.width as f32 + 4.0);
        let y = y.clamp(-4.0, win.height as f32 + 4.0);
        let (bx, by) = (floor(x), floor(y));
        let (mut wx, mut wy) = ([0f32; 6], [0f32; 6]);
        let (off, _) = weights(kind, x - bx as f32, &mut wx);
        weights(kind, y - by as f32, &mut wy);
        Taps {
            x0: bx as isize + off,
            y0: by as isize + off,
            wx: std::array::from_fn(|i| wx[i]),
            wy: std::array::from_fn(|i| wy[i]),
        }
    }
}

/// Pixels whose positions and weights are computed together.
const RUN: usize = 16;

/// The filters of a run of pixels, computed in loops over the run so that they vectorise.
#[derive(Clone, Copy)]
struct Run<const N: usize> {
    taps: [Taps<N>; RUN],
}

impl<const N: usize> Run<N> {
    fn empty() -> Self {
        Run { taps: [Taps { x0: 0, y0: 0, wx: [0.0; N], wy: [0.0; N] }; RUN] }
    }

    /// The filters at image positions `(u[k], v[k])`.
    #[inline(always)]
    fn fill(&mut self, win: &Window, u: &[f32; RUN], v: &[f32; RUN], kind: Resampling) {
        let (right, bottom) = (win.width as f32 + 4.0, win.height as f32 + 4.0);
        if kind == Resampling::Lanczos3 {
            for (k, t) in self.taps.iter_mut().enumerate() {
                let x = u[k].clamp(-4.0, right);
                let y = v[k].clamp(-4.0, bottom);
                let (bx, by) = (floor(x), floor(y));
                let (mut wx, mut wy) = ([0f32; 6], [0f32; 6]);
                weights(kind, x - bx as f32, &mut wx);
                weights(kind, y - by as f32, &mut wy);
                (t.wx, t.wy) = (std::array::from_fn(|i| wx[i]), std::array::from_fn(|i| wy[i]));
                (t.x0, t.y0) = (bx as isize - 2, by as isize - 2);
            }
            return;
        }
        // Positions and fractions of the whole run, in loops over the pixels (vectorised), then
        // the weights, one tap at a time over the pixels, and last the packing per pixel.
        let (mut bx, mut by) = ([0i32; RUN], [0i32; RUN]);
        let (mut fx, mut fy) = ([0f32; RUN], [0f32; RUN]);
        for k in 0..RUN {
            let (x, y) = (u[k].clamp(-4.0, right), v[k].clamp(-4.0, bottom));
            (bx[k], by[k]) = (floor(x), floor(y));
            (fx[k], fy[k]) = (x - bx[k] as f32, y - by[k] as f32);
        }
        let off: i32 = if kind == Resampling::Bilinear { 0 } else { -1 };
        let (mut wx, mut wy) = ([[0f32; RUN]; 4], [[0f32; RUN]; 4]);
        if kind == Resampling::Bilinear {
            for k in 0..RUN {
                (wx[0][k], wx[1][k], wy[0][k], wy[1][k]) = (1.0 - fx[k], fx[k], 1.0 - fy[k], fy[k]);
            }
        } else {
            const A: [f32; 4] = [-0.5, 1.5, -1.5, 0.5];
            const B: [f32; 4] = [1.0, -2.5, 2.0, -0.5];
            const C: [f32; 4] = [-0.5, 0.0, 0.5, 0.0];
            const D: [f32; 4] = [0.0, 1.0, 0.0, 0.0];
            for i in 0..4 {
                for k in 0..RUN {
                    wx[i][k] = ((A[i] * fx[k] + B[i]) * fx[k] + C[i]) * fx[k] + D[i];
                    wy[i][k] = ((A[i] * fy[k] + B[i]) * fy[k] + C[i]) * fy[k] + D[i];
                }
            }
        }
        for (k, t) in self.taps.iter_mut().enumerate() {
            t.wx = std::array::from_fn(|i| if i < 4 { wx[i][k] } else { 0.0 });
            t.wy = std::array::from_fn(|i| if i < 4 { wy[i][k] } else { 0.0 });
            (t.x0, t.y0) = ((bx[k] + off) as isize, (by[k] + off) as isize);
        }
    }
}

/// Per-thread scratch of [`Stream::row`]: the grid's nodes at the row, each pixel as measured,
/// and the black pixels.
type Scratch<'a> = (&'a mut [Vec<[f32; 2]>; 3], &'a mut Vec<[f32; 3]>, &'a mut Vec<usize>);

/// What the bands of one correction share.
pub(crate) struct Stream<'a> {
    pub grid: Option<&'a SamplingGrid>,
    pub area: Area,
    pub source_gains: Vec<GainTable>,
    pub destination_gains: Vec<GainTable>,
    pub resampling: Resampling,
    pub black_outside: bool,
    /// Steps on whole rows of the corrected image, before colour.
    pub post: Option<&'a Post<'a>>,
    /// Without aberration the three channels share their positions.
    shared: bool,
}

impl<'a> Stream<'a> {
    pub fn new(
        grid: Option<&'a SamplingGrid>,
        area: Area,
        source_gains: &[Gain<'_>],
        destination_gains: &[Gain<'_>],
        resampling: Resampling,
        black_outside: bool,
        post: Option<&'a Post<'a>>,
    ) -> Self {
        let shared = grid.is_none_or(|g| g.positions[0] == g.positions[1] && g.positions[2] == g.positions[1]);
        Stream {
            grid,
            area,
            source_gains: source_gains.iter().map(GainTable::new).collect(),
            destination_gains: destination_gains.iter().map(GainTable::new).collect(),
            resampling,
            black_outside,
            post,
            shared,
        }
    }

    /// The camera rows `lo..hi` that output rows `j0..j1` read.
    pub fn source_rows(&self, win: &Window, j0: usize, j1: usize) -> (usize, usize) {
        let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
        match self.grid {
            None => {
                for j in [j0, j1 - 1] {
                    let y = win.local(self.area.position(0.0, j as f64)[1] as f32);
                    (min, max) = (min.min(y), max.max(y));
                }
            }
            Some(g) => {
                // Positions between nodes are interpolated from them: the nodes around the
                // band bound every position in it.
                let (columns, cell) = (g.columns as usize, g.cell as usize);
                let first = (j0 / cell).min(g.rows as usize - 2);
                let last = ((j1 - 1) / cell + 1).min(g.rows as usize - 1);
                for c in 0..3 {
                    for p in &g.positions[c][first * columns..(last + 1) * columns] {
                        let y = win.local(p[1]);
                        (min, max) = (min.min(y), max.max(y));
                    }
                }
            }
        }
        // Six taps reach three rows beyond a position; the supersampled positions of a
        // shrinking mapping lie a quarter of an output pixel further.
        let clamp = |v: f32| if v.is_finite() { v.clamp(0.0, win.height as f32) } else { 0.0 };
        let lo = (clamp(min) as usize).saturating_sub(5).min(win.height - 1);
        let hi = (clamp(max) as usize + 7).min(win.height).max(lo + 1);
        (lo, hi)
    }

    /// Fill `out` (`area.width` pixels per row, rows `j0..`) with `finish(corrected,
    /// measured)`. Returns the number of pixels the source does not cover.
    pub fn render<F>(&self, win: &Window, j0: usize, out: &mut [f32], parallel: bool, finish: &F) -> u64
    where
        F: Finish,
    {
        match self.resampling {
            Resampling::Bilinear => self.render_taps::<2, F>(win, j0, out, parallel, finish),
            Resampling::Bicubic => self.render_taps::<4, F>(win, j0, out, parallel, finish),
            Resampling::Lanczos3 => self.render_taps::<6, F>(win, j0, out, parallel, finish),
        }
    }

    fn render_taps<const N: usize, F>(
        &self,
        win: &Window,
        j0: usize,
        out: &mut [f32],
        parallel: bool,
        finish: &F,
    ) -> u64
    where
        F: Finish,
    {
        let area = self.area;
        let outside = AtomicU64::new(0);
        par::for_each_row_chunk(out, area.width * 3, 4, parallel, |first, chunk| {
            let mut nodes: [Vec<[f32; 2]>; 3] = Default::default();
            // Each pixel of the row as measured, and the black ones (with steps after the sampling).
            let mut held: Vec<[f32; 3]> = Vec::new();
            let mut black: Vec<usize> = Vec::new();
            let mut missed = 0;
            for (j, row) in chunk.chunks_exact_mut(area.width * 3).enumerate() {
                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("avx2") {
                    // SAFETY: the CPU supports AVX2 (checked above).
                    missed += unsafe {
                        self.row_avx2::<N, F>(win, j0 + first + j, row, (&mut nodes, &mut held, &mut black), finish)
                    };
                    continue;
                }
                missed += self.row::<N, F>(win, j0 + first + j, row, (&mut nodes, &mut held, &mut black), finish);
            }
            outside.fetch_add(missed, Ordering::Relaxed);
        });
        outside.into_inner()
    }

    /// [`Stream::row`] compiled for AVX2: the same operations on wider vectors.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn row_avx2<const N: usize, F>(
        &self,
        win: &Window,
        j: usize,
        row: &mut [f32],
        scratch: Scratch<'_>,
        finish: &F,
    ) -> u64
    where
        F: Finish,
    {
        self.row::<N, F>(win, j, row, scratch, finish)
    }

    /// One output row. `nodes` is scratch space for the grid's nodes interpolated to it.
    #[inline(always)]
    fn row<const N: usize, F>(
        &self,
        win: &Window,
        j: usize,
        row: &mut [f32],
        (nodes, held, black): Scratch<'_>,
        finish: &F,
    ) -> u64
    where
        F: Finish,
    {
        held.clear();
        black.clear();
        let area = self.area;
        let kind = self.resampling;
        let (wmax, hmax) = (win.width as f32 - 0.5, win.height as f32 - 0.5);
        let y = j as f32;
        if let Some(g) = self.grid {
            let (columns, cell) = (g.columns as usize, g.cell as f32);
            let v = y / cell;
            let line = (v as usize).min(g.rows as usize - 2);
            let f = v - line as f32;
            for (c, out) in nodes.iter_mut().enumerate() {
                let (above, below) = g.positions[c][line * columns..][..2 * columns].split_at(columns);
                out.clear();
                out.extend(above.iter().zip(below).map(|(a, b)| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]));
            }
        }
        let mut missed = 0;
        let channels = if self.shared { 1 } else { 3 };
        let step = win.step as f32;
        let (offset, scale) = ((step - 1.0) * 0.5, 1.0 / step);
        let mut runs: [Run<N>; 3] = [Run::empty(); 3];
        // The cells of the grid are no wider than a run and divide it.
        let spacing = self.grid.map_or(RUN, |g| g.cell as usize);
        debug_assert!(RUN % spacing == 0);
        for (run, out) in row.chunks_mut(RUN * 3).enumerate() {
            let i0 = run * RUN;
            let len = out.len() / 3;
            // Per cell of the grid: does the mapping shrink enough to sample four positions?
            let mut four = [false; RUN];
            if let Some(g) = self.grid {
                for (part, flags) in four.chunks_mut(spacing).enumerate() {
                    flags.fill(g.minifies((i0 + part * spacing) as f32, y, area.step as f32));
                }
            }
            let gains = !self.source_gains.is_empty() || !self.destination_gains.is_empty();
            let destination: [[f32; 2]; RUN] = if gains || self.grid.is_none() {
                std::array::from_fn(|k| area.position((i0 + k) as f64, j as f64).map(|v| v as f32))
            } else {
                [[0.0; 2]; RUN]
            };
            // Source positions per channel in active-area coordinates, and in image ones.
            let mut source = [[[0f32; 2]; RUN]; 3];
            let mut u = [[0f32; RUN]; 3];
            let mut v = [[0f32; RUN]; 3];
            for c in 0..channels {
                match self.grid {
                    Some(g) => {
                        // A run covers one cell of the grid, or several finer ones.
                        let inverse = 1.0 / spacing as f32;
                        for (part, at) in source[c].chunks_mut(spacing).enumerate() {
                            let x0 = i0 + part * spacing;
                            let node = (x0 / spacing).min(g.columns as usize - 2);
                            let (a, b) = (nodes[c][node], nodes[c][node + 1]);
                            // Positions beyond the last cell are extrapolated from it.
                            let first = x0 as f32 - (node * spacing) as f32;
                            for (k, at) in at.iter_mut().enumerate() {
                                let f = (first + k as f32) * inverse;
                                *at = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
                            }
                        }
                    }
                    None => source[c] = destination,
                }
                for k in 0..RUN {
                    u[c][k] = (source[c][k][0] - offset) * scale;
                    v[c][k] = (source[c][k][1] - offset) * scale;
                }
            }
            for c in channels..3 {
                (source[c], u[c], v[c]) = (source[0], u[0], v[0]);
            }
            if self.grid.is_some() && four.contains(&false) {
                for c in 0..channels {
                    runs[c].fill(win, &u[c], &v[c], kind);
                }
            }
            for (k, px) in out.chunks_exact_mut(3).enumerate().take(len) {
                let mut covered = true;
                for c in 0..channels {
                    let (a, b) = (u[c][k], v[c][k]);
                    covered &= a >= -0.5 && a <= wmax && b >= -0.5 && b <= hmax;
                }
                let mut measured: [f32; 3] = match self.grid {
                    None => {
                        // No geometry: the pixel itself.
                        let col = ((u[1][k] + 0.5).max(0.0) as usize).min(win.width - 1);
                        let line = ((v[1][k] + 0.5).max(0.0) as usize).min(win.height - 1);
                        [win.at(0, col, line), win.at(1, col, line), win.at(2, col, line)]
                    }
                    Some(g) if four[k] => std::array::from_fn(|c| {
                        let x = (i0 + k) as f32;
                        let mut sum = 0.0;
                        for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                            let s = g.source(c, x + dx, y + dy);
                            sum += win.sample(c, &Taps::<N>::new(win, [win.local(s[0]), win.local(s[1])], kind));
                        }
                        sum * 0.25
                    }),
                    Some(_) if self.shared => {
                        let t = &runs[0].taps[k];
                        [win.sample(0, t), win.sample(1, t), win.sample(2, t)]
                    }
                    Some(_) => [
                        win.sample(0, &runs[0].taps[k]),
                        win.sample(1, &runs[1].taps[k]),
                        win.sample(2, &runs[2].taps[k]),
                    ],
                };
                let mut corrected = measured;
                if gains {
                    // Channels at one position share its gain.
                    for g in &self.source_gains {
                        if self.shared {
                            g.apply_pixel(&mut corrected, source[0][k]);
                        } else {
                            for (v, at) in corrected.iter_mut().zip(&source) {
                                *v = g.apply(*v, at[k]);
                            }
                        }
                    }
                    for g in &self.destination_gains {
                        g.apply_pixel(&mut corrected, destination[k]);
                    }
                }
                if !covered {
                    missed += 1;
                    if self.black_outside {
                        (corrected, measured) = ([0.0; 3], [0.0; 3]);
                    }
                }
                px.copy_from_slice(&corrected);
                held.push(measured);
                if self.post.is_some() && !covered && self.black_outside {
                    black.push(i0 + k);
                }
            }
        }
        if let Some(post) = self.post {
            post.apply(j, row);
            for &i in black.iter() {
                row[3 * i..3 * i + 3].fill(0.0);
            }
        }
        finish.row(row, held);
        missed
    }
}

/// [`MINIFICATION`] is what [`SamplingGrid::minifies`] tests: a position further than that from
/// its neighbour is outside the rows [`Stream::source_rows`] reserves for.
const _: () = assert!(MINIFICATION < 4.0);

#[cfg(test)]
mod tests {
    use super::super::engine::{self, Pass, Planes};
    use super::super::model::{ChannelWarp, RadialFn, Warp};
    use super::*;

    fn warp(scale: [f64; 3], r2: f64) -> Warp {
        Warp {
            center: [159.5, 119.5],
            radius: 200.0,
            pixel_aspect: 1.0,
            channels: std::array::from_fn(|c| ChannelWarp::radial(RadialFn::Polynomial(vec![scale[c], 0.0, r2]))),
        }
    }

    /// The streamed renderer against the whole-image reference, with and without aberration,
    /// for every filter, with a mapping that leaves the source and one that shrinks.
    #[test]
    fn streaming_matches_the_reference() {
        let (w, h) = (320usize, 240usize);
        let rgb: Vec<f32> =
            (0..w * h * 3).map(|i| ((i.wrapping_mul(2_654_435_761) >> 9) % 1000) as f32 / 1000.0).collect();
        let area = Area { x: 0.0, y: 0.0, width: w, height: h, step: 1.0 };
        for model in [warp([1.0; 3], -0.12), warp([1.002, 1.0, 0.997], 0.15), warp([1.6; 3], 0.05)] {
            for kind in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
                let grid = SamplingGrid::new(Some(&model), area, 1.0, 1.0, 16, false);
                let pass = Pass {
                    grid: Some(&grid),
                    area,
                    source_gains: &[],
                    destination_gains: &[],
                    resampling: kind,
                    black_outside: false,
                    post: None,
                };
                let mut want = vec![0f32; w * h * 3];
                let src = Planes { rgb: &rgb, width: w, height: h, step: 1.0 };
                let missed = engine::render(src, &pass, &mut want, false, &|c, _| c);
                let stream = Stream::new(Some(&grid), area, &[], &[], kind, false, None);
                let mut win = Window::new(w, h, 1.0);
                let mut developed = 0;
                let mut got = vec![0f32; w * h * 3];
                let mut got_missed = 0;
                for (b, out) in got.chunks_mut(w * 3 * 32).enumerate() {
                    let (j0, j1) = (b * 32, b * 32 + out.len() / (w * 3));
                    let (lo, hi) = stream.source_rows(&win, j0, j1);
                    win.cover(lo, hi, &mut |a, z, out| {
                        developed += z - a;
                        for (row, px) in out.chunks_exact_mut(3 * w).zip(rgb[a * w * 3..z * w * 3].chunks_exact(3 * w))
                        {
                            for x in 0..w {
                                (row[x], row[w + x], row[2 * w + x]) = (px[3 * x], px[3 * x + 1], px[3 * x + 2]);
                            }
                        }
                        Ok(())
                    })
                    .unwrap();
                    got_missed += stream.render(&win, j0, out, true, &|c, _| c);
                }
                assert_eq!(got_missed, missed);
                let worst = want.iter().zip(&got).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                assert!(worst < 2e-6, "{kind:?}: {worst}");
                // A monotonic mapping develops each camera row once.
                assert!(developed <= h + 32, "{developed} rows developed of {h}");
            }
        }
    }
}
