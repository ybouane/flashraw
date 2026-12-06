//! Execution of a lens correction: the output area, the grid of source positions,
//! resampling, and the pass that hands corrected camera values to the colour stage.

use super::model::{RadialGain, Warp};
use super::{LensCorrectionOptions, LensCrop, LensReport, Plan, PlanStep, Resampling, WarpStep};
use crate::opcodes::binnable;
use crate::{Error, FlashRaw, Result};
use flashraw_codecs::dng_opcodes::{self, PlaneImage};
use flashraw_core::par;
use std::sync::atomic::{AtomicU64, Ordering};

/// Output pixels between two nodes of the position grid. The correction is smooth: for real
/// lenses linear interpolation between nodes this far apart stays within a hundredth of a
/// pixel of the model; [`cell_for`] takes a finer grid where it would not.
pub(super) const CELL: usize = 16;
/// The interpolation error a grid may have, in source pixels.
const GRID_ERROR: f64 = 0.02;

/// The grid spacing for a mapping: [`CELL`], halved (down to 4) while the interpolated
/// position at the middle of a cell, where it is worst, is more than [`GRID_ERROR`] off.
pub(super) fn cell_for(warp: &Warp, area: Area, distortion: f64, aberration: f64) -> usize {
    let source = |c: usize, i: f64, j: f64| warp.source_with(c, area.position(i, j), distortion, aberration);
    let worst = |cell: usize| {
        let c = cell as f64;
        // Cells on a 17 x 17 lattice over the image, edges and centre included.
        let at = |k: usize, len: usize| ((len.saturating_sub(cell) * k / 16) as f64 / c).floor() * c;
        let mut worst = 0.0f64;
        for ky in 0..=16 {
            for kx in 0..=16 {
                let (x, y) = (at(kx, area.width), at(ky, area.height));
                for ch in 0..3 {
                    let corners =
                        [source(ch, x, y), source(ch, x + c, y), source(ch, x, y + c), source(ch, x + c, y + c)];
                    let middle = source(ch, x + c / 2.0, y + c / 2.0);
                    let error: [f64; 2] =
                        std::array::from_fn(|k| corners.iter().map(|p| p[k]).sum::<f64>() / 4.0 - middle[k]);
                    worst = worst.max(error[0].hypot(error[1]));
                }
            }
        }
        worst
    };
    [CELL, CELL / 2].into_iter().find(|&cell| worst(cell) <= GRID_ERROR).unwrap_or(CELL / 4)
}
/// A source step per output pixel above this is resampled from four positions.
pub(super) const MINIFICATION: f32 = 1.25;

/// A linear image of three interleaved channels covering the active area, at full
/// resolution or reduced by an integer factor.
#[derive(Clone, Copy)]
pub(crate) struct Planes<'a> {
    pub rgb: &'a [f32],
    pub width: usize,
    pub height: usize,
    /// Active-area pixels per image pixel (2 for half-size development).
    pub step: f64,
}

impl Planes<'_> {
    /// Image coordinates of an active-area position.
    #[inline]
    fn local(&self, p: f32) -> f32 {
        // `step` is a small whole number: its reciprocal is exact for 1, 2 and 4.
        let step = self.step as f32;
        (p - (step - 1.0) * 0.5) * (1.0 / step)
    }
}

/// The destination area of a correction, in active-area coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Area {
    pub x: f64,
    pub y: f64,
    /// Output pixels.
    pub width: usize,
    pub height: usize,
    /// Active-area pixels per output pixel.
    pub step: f64,
}

impl Area {
    #[inline]
    pub(super) fn position(&self, i: f64, j: f64) -> [f64; 2] {
        let half = (self.step - 1.0) * 0.5;
        [self.x + i * self.step + half, self.y + j * self.step + half]
    }
}

/// Source positions of an output image on a regular grid, for resampling or for a shader:
/// the node `(i, j)` belongs to output pixel `(i * cell, j * cell)` and holds, per channel,
/// the position to sample in the captured image (active-area pixels). Positions between
/// nodes are interpolated linearly.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SamplingGrid {
    /// Output pixels between nodes.
    pub cell: u32,
    /// Nodes per row.
    pub columns: u32,
    /// Rows of nodes.
    pub rows: u32,
    /// Output width.
    pub width: u32,
    /// Output height.
    pub height: u32,
    /// Positions of red, green and blue, row by row.
    pub positions: [Vec<[f32; 2]>; 3],
}

impl SamplingGrid {
    pub(crate) fn new(
        warp: Option<&Warp>,
        area: Area,
        distortion: f64,
        aberration: f64,
        cell: usize,
        parallel: bool,
    ) -> Self {
        let cell = cell.max(1);
        let columns = area.width.div_ceil(cell) + 1;
        let rows = area.height.div_ceil(cell) + 1;
        let positions = std::array::from_fn(|c| {
            let mut out = vec![[0f32; 2]; columns * rows];
            par::for_each_row_chunk(&mut out, columns, 4, parallel, |first, chunk| {
                for (j, row) in chunk.chunks_exact_mut(columns).enumerate() {
                    for (i, node) in row.iter_mut().enumerate() {
                        let p = area.position((i * cell) as f64, ((first + j) * cell) as f64);
                        let s = warp.map_or(p, |w| w.source_with(c, p, distortion, aberration));
                        *node = [s[0] as f32, s[1] as f32];
                    }
                }
            });
            out
        });
        SamplingGrid {
            cell: cell as u32,
            columns: columns as u32,
            rows: rows as u32,
            width: area.width as u32,
            height: area.height as u32,
            positions,
        }
    }

    /// The source position of channel `c` for output position `(x, y)`.
    #[inline]
    pub fn source(&self, c: usize, x: f32, y: f32) -> [f32; 2] {
        let cell = self.cell as f32;
        let (u, v) = ((x / cell).max(0.0), (y / cell).max(0.0));
        let i = (u as usize).min(self.columns as usize - 2);
        let j = (v as usize).min(self.rows as usize - 2);
        let (fu, fv) = (u - i as f32, v - j as f32);
        let w = self.columns as usize;
        let g = &self.positions[c];
        let (a, b, d, e) = (g[j * w + i], g[j * w + i + 1], g[(j + 1) * w + i], g[(j + 1) * w + i + 1]);
        std::array::from_fn(|k| {
            let top = a[k] + (b[k] - a[k]) * fu;
            let bottom = d[k] + (e[k] - d[k]) * fu;
            top + (bottom - top) * fv
        })
    }

    /// Output pixels per source pixel is below `1 / MINIFICATION` around `(x, y)`.
    pub(super) fn minifies(&self, x: f32, y: f32, step: f32) -> bool {
        let p = self.source(1, x, y);
        let right = self.source(1, x + 1.0, y);
        let down = self.source(1, x, y + 1.0);
        let along = |q: [f32; 2]| (q[0] - p[0]).hypot(q[1] - p[1]);
        along(right).max(along(down)) > step * MINIFICATION
    }
}

/// The six normalised Lanczos-3 weights for a sample at fraction `f` (0 to 1).
///
/// Their arguments are whole samples apart, so their sines follow from a few of them by the
/// angle identities. The two taps next to the position are divided by a small distance and
/// take their own arguments, which are exact there.
#[inline(always)]
fn lanczos3(f: f32, out: &mut [f32; 6]) {
    use std::f32::consts::PI;
    const THIRD: f32 = PI / 3.0;
    const HALF_ROOT_3: f32 = 0.866_025_4;
    // sin(pi f), from the nearer end.
    let s = (PI * f.min(1.0 - f)).sin();
    let (third_sin, third_cos) = (THIRD * f).sin_cos();
    // sin(pi x / 3) at x = f + 2, f + 1, f, f - 1, f - 2, f - 3.
    let thirds = [
        -0.5 * third_sin + HALF_ROOT_3 * third_cos,
        0.5 * third_sin + HALF_ROOT_3 * third_cos,
        third_sin,
        -(THIRD * (1.0 - f)).sin(),
        -0.5 * third_sin - HALF_ROOT_3 * third_cos,
        -third_sin,
    ];
    let mut sum = 0.0;
    for (i, (w, third)) in out.iter_mut().zip(thirds).enumerate() {
        let x = f - (i as f32 - 2.0);
        // sin(pi x) = sin(pi f), negated for an odd number of samples between them.
        let sine = if i % 2 == 0 { s } else { -s };
        *w = if x.abs() < 1e-4 { 1.0 } else { 3.0 * sine * third / (PI * x * (PI * x)) };
        sum += *w;
    }
    out.iter_mut().for_each(|w| *w /= sum);
}

/// Filter weights for a sample at fraction `f` past the base sample, and the offset of the
/// first weight from the base.
#[inline(always)]
pub(super) fn weights(kind: Resampling, f: f32, out: &mut [f32; 6]) -> (isize, usize) {
    match kind {
        Resampling::Bilinear => {
            out[0] = 1.0 - f;
            out[1] = f;
            (0, 2)
        }
        Resampling::Bicubic => {
            let (f2, f3) = (f * f, f * f * f);
            out[0] = -0.5 * f3 + f2 - 0.5 * f;
            out[1] = 1.5 * f3 - 2.5 * f2 + 1.0;
            out[2] = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
            out[3] = 0.5 * f3 - 0.5 * f2;
            (-1, 4)
        }
        Resampling::Lanczos3 => {
            lanczos3(f, out);
            (-2, 6)
        }
    }
}

/// Channels `first..first + C` of `src` at image position `(x, y)` with an `N`-tap filter,
/// edges repeated.
#[inline(always)]
fn sample<const N: usize, const C: usize>(
    src: &Planes<'_>,
    first: usize,
    x: f32,
    y: f32,
    kind: Resampling,
) -> [f32; C] {
    let (w, h) = (src.width as isize, src.height as isize);
    let x = x.clamp(-4.0, w as f32 + 4.0);
    let y = y.clamp(-4.0, h as f32 + 4.0);
    let (bx, by) = (x.floor(), y.floor());
    let mut wx = [0f32; 6];
    let mut wy = [0f32; 6];
    let (off, _) = weights(kind, x - bx, &mut wx);
    weights(kind, y - by, &mut wy);
    let (x0, y0) = (bx as isize + off, by as isize + off);
    let n = N as isize;
    let mut sum = [0f32; C];
    if x0 >= 0 && y0 >= 0 && x0 + n <= w && y0 + n <= h {
        // Inside the image: whole rows of taps, without per-tap clamping.
        let stride = src.width * 3;
        let mut at = (y0 as usize * src.width + x0 as usize) * 3;
        for &kw in &wy[..N] {
            let row = &src.rgb[at..at + N * 3];
            let mut line = [0f32; C];
            for (taps, &lw) in row.chunks_exact(3).zip(&wx[..N]) {
                for (k, l) in line.iter_mut().enumerate() {
                    *l += lw * taps[first + k];
                }
            }
            for (s, l) in sum.iter_mut().zip(line) {
                *s += kw * l;
            }
            at += stride;
        }
    } else {
        for (j, &kw) in wy[..N].iter().enumerate() {
            let row = (y0 + j as isize).clamp(0, h - 1) as usize * src.width;
            for (i, &lw) in wx[..N].iter().enumerate() {
                let col = (x0 + i as isize).clamp(0, w - 1) as usize;
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += kw * lw * src.rgb[(row + col) * 3 + first + k];
                }
            }
        }
    }
    sum
}

/// A gain with its strength applied.
#[derive(Clone, Copy)]
pub(crate) struct Gain<'a> {
    pub model: &'a RadialGain,
    pub strength: f32,
    /// Clip to white afterwards (DNG opcodes).
    pub clamp: bool,
}

/// A [`Gain`] tabulated over the squared radius, so that applying it per sample costs a
/// lookup instead of the evaluation of a curve.
pub(crate) struct GainTable {
    center: [f32; 2],
    aspect: f32,
    /// Table index per squared pixel distance.
    scale: f32,
    values: Vec<f32>,
    /// The largest table position read.
    last: f32,
    clamp: bool,
}

/// Table sizes tried for a gain, the smallest whose interpolation is accurate enough.
const GAIN_STEPS: [usize; 3] = [1024, 4096, 16384];
/// The interpolation error a gain table may have, relative to the gain.
const GAIN_ERROR: f64 = 2e-5;
/// The table reaches this normalised radius; positions beyond it keep its last gain.
const GAIN_REACH: f64 = 1.5;

impl GainTable {
    pub(super) fn new(gain: &Gain<'_>) -> Self {
        let model = gain.model;
        let reach2 = GAIN_REACH * GAIN_REACH;
        // The gain at table position `u` (entries) of a table of `steps` intervals.
        let at = |u: f64, steps: usize| {
            let r = (reach2 * u / steps as f64).sqrt();
            1.0 + (model.at_radius(r) - 1.0) * f64::from(gain.strength)
        };
        let accurate = |&steps: &usize| {
            (0..steps).step_by(steps / 512).all(|i| {
                let (a, b, middle) = (at(i as f64, steps), at(i as f64 + 1.0, steps), at(i as f64 + 0.5, steps));
                ((a + b) / 2.0 - middle).abs() <= GAIN_ERROR * middle.abs()
            })
        };
        let steps = GAIN_STEPS.into_iter().find(accurate).unwrap_or(GAIN_STEPS[GAIN_STEPS.len() - 1]);
        GainTable {
            center: model.center.map(|v| v as f32),
            aspect: model.pixel_aspect as f32,
            scale: (steps as f64 / (reach2 * model.radius * model.radius)) as f32,
            values: (0..=steps).map(|i| at(i as f64, steps) as f32).collect(),
            last: steps as f32 - 0.001,
            clamp: gain.clamp,
        }
    }

    /// The table for a shader: `(centre, aspect, entries per squared pixel, values, clip)`.
    #[cfg(feature = "gpu")]
    pub(crate) fn parts(&self) -> ([f32; 2], f32, f32, &[f32], bool) {
        (self.center, self.aspect, self.scale, &self.values, self.clamp)
    }

    /// The gain at active-area position `at`; [`GainTable::scaled`] applies it.
    #[inline(always)]
    pub(super) fn factor(&self, at: [f32; 2]) -> f32 {
        let dx = at[0] - self.center[0];
        let dy = (at[1] - self.center[1]) * self.aspect;
        let u = ((dx * dx + dy * dy) * self.scale).min(self.last);
        let i = u as usize;
        let (a, b) = (self.values[i], self.values[i + 1]);
        a + (b - a) * (u - i as f32)
    }

    /// `v` with a gain of [`GainTable::factor`].
    #[inline(always)]
    pub(super) fn scaled(&self, v: f32, factor: f32) -> f32 {
        let v = v * factor;
        if self.clamp { v.min(1.0) } else { v }
    }

    #[inline(always)]
    pub(super) fn apply(&self, v: f32, at: [f32; 2]) -> f32 {
        self.scaled(v, self.factor(at))
    }

    /// All three channels of one pixel at one position.
    #[inline(always)]
    pub(super) fn apply_pixel(&self, pixel: &mut [f32], at: [f32; 2]) {
        let factor = self.factor(at);
        for v in pixel {
            *v = self.scaled(*v, factor);
        }
    }
}

/// How one pass over the output reads its source.
pub(crate) struct Pass<'a> {
    pub grid: Option<&'a SamplingGrid>,
    pub area: Area,
    /// Gains of the captured image (applied at source positions).
    pub source_gains: &'a [Gain<'a>],
    /// Gains of the corrected image (applied at destination positions).
    pub destination_gains: &'a [Gain<'a>],
    pub resampling: Resampling,
    /// Pixels outside the source are black instead of repeating the edge.
    pub black_outside: bool,
    /// Steps on whole rows of the corrected image, before colour.
    pub post: Option<&'a Post<'a>>,
}

/// What turns the corrected camera values of a pixel into the finished one. `measured` is the
/// pixel without the gains (the highlight modes read it).
pub(crate) trait Finish: Sync {
    fn pixel(&self, corrected: [f32; 3], measured: [f32; 3]) -> [f32; 3];

    /// A row: `corrected` (interleaved, finished in place) and the `measured` pixels.
    fn row(&self, corrected: &mut [f32], measured: &[[f32; 3]]) {
        for (px, m) in corrected.chunks_exact_mut(3).zip(measured) {
            let v = self.pixel([px[0], px[1], px[2]], *m);
            px.copy_from_slice(&v);
        }
    }
}

impl<F: Fn([f32; 3], [f32; 3]) -> [f32; 3] + Sync> Finish for F {
    fn pixel(&self, corrected: [f32; 3], measured: [f32; 3]) -> [f32; 3] {
        self(corrected, measured)
    }
}

/// Fill `out` (`area.width * area.height` pixels) with `finish(corrected, measured)`:
/// `corrected` is the resampled pixel with the gains, `measured` the same without them.
/// Returns the number of pixels the source does not cover.
pub(crate) fn render<F>(src: Planes<'_>, pass: &Pass<'_>, out: &mut [f32], parallel: bool, finish: &F) -> u64
where
    F: Finish,
{
    match pass.resampling {
        Resampling::Bilinear => render_taps::<2, F>(src, pass, out, parallel, finish),
        Resampling::Bicubic => render_taps::<4, F>(src, pass, out, parallel, finish),
        Resampling::Lanczos3 => render_taps::<6, F>(src, pass, out, parallel, finish),
    }
}

fn render_taps<const N: usize, F>(src: Planes<'_>, pass: &Pass<'_>, out: &mut [f32], parallel: bool, finish: &F) -> u64
where
    F: Finish,
{
    let area = pass.area;
    let kind = pass.resampling;
    let outside = AtomicU64::new(0);
    let (wmax, hmax) = (src.width as f32 - 0.5, src.height as f32 - 0.5);
    let source_gains: Vec<GainTable> = pass.source_gains.iter().map(GainTable::new).collect();
    let destination_gains: Vec<GainTable> = pass.destination_gains.iter().map(GainTable::new).collect();
    // Without aberration the three channels share their positions and their filter weights.
    let shared = pass.grid.is_none_or(|g| g.positions[0] == g.positions[1] && g.positions[2] == g.positions[1]);
    par::for_each_row_chunk(out, area.width.max(1) * 3, 8, parallel, |first, chunk| {
        let mut missed = 0u64;
        // The grid's nodes interpolated to the current row.
        let mut nodes: [Vec<[f32; 2]>; 3] = Default::default();
        // Each pixel of the row as measured, and the black ones (with steps after the sampling).
        let mut held: Vec<[f32; 3]> = Vec::new();
        let mut black: Vec<usize> = Vec::new();
        for (j, row) in chunk.chunks_exact_mut(area.width * 3).enumerate() {
            held.clear();
            black.clear();
            let y = (first + j) as f32;
            if let Some(g) = pass.grid {
                let (columns, cell) = (g.columns as usize, g.cell as f32);
                let v = y / cell;
                let line = (v as usize).min(g.rows as usize - 2);
                let f = v - line as f32;
                for (c, out) in nodes.iter_mut().enumerate() {
                    let (above, below) = g.positions[c][line * columns..][..2 * columns].split_at(columns);
                    out.clear();
                    out.extend(
                        above.iter().zip(below).map(|(a, b)| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]),
                    );
                }
            }
            let mut four = false;
            for (i, px) in row.chunks_exact_mut(3).enumerate() {
                let x = i as f32;
                let destination = area.position(i as f64, (first + j) as f64).map(|v| v as f32);
                let mut source = [destination; 3];
                if let Some(g) = pass.grid {
                    let cell = g.cell as usize;
                    if i % cell == 0 {
                        four = g.minifies(x, y, area.step as f32);
                    }
                    let node = (i / cell).min(g.columns as usize - 2);
                    let f = (x - (node * cell) as f32) / cell as f32;
                    for (s, n) in source.iter_mut().zip(&nodes) {
                        let (a, b) = (n[node], n[node + 1]);
                        *s = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
                    }
                }
                let local = source.map(|s| [src.local(s[0]), src.local(s[1])]);
                let covered = local.iter().all(|[u, v]| *u >= -0.5 && *u <= wmax && *v >= -0.5 && *v <= hmax);
                let mut measured: [f32; 3] = match pass.grid {
                    None => {
                        // No geometry: the pixel itself.
                        let [u, v] = local[1];
                        let col = (u.round().max(0.0) as usize).min(src.width - 1);
                        let line = (v.round().max(0.0) as usize).min(src.height - 1);
                        let p = &src.rgb[(line * src.width + col) * 3..][..3];
                        [p[0], p[1], p[2]]
                    }
                    Some(g) if four => std::array::from_fn(|c| {
                        let mut sum = 0.0;
                        for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                            let s = g.source(c, x + dx, y + dy);
                            sum += sample::<N, 1>(&src, c, src.local(s[0]), src.local(s[1]), kind)[0];
                        }
                        sum * 0.25
                    }),
                    Some(_) if shared => sample::<N, 3>(&src, 0, local[1][0], local[1][1], kind),
                    Some(_) => std::array::from_fn(|c| sample::<N, 1>(&src, c, local[c][0], local[c][1], kind)[0]),
                };
                let mut corrected = measured;
                // Channels at one position share its gain.
                for g in &source_gains {
                    if shared {
                        g.apply_pixel(&mut corrected, source[1]);
                    } else {
                        for (v, &at) in corrected.iter_mut().zip(&source) {
                            *v = g.apply(*v, at);
                        }
                    }
                }
                for g in &destination_gains {
                    g.apply_pixel(&mut corrected, destination);
                }
                if !covered {
                    missed += 1;
                    if pass.black_outside {
                        (corrected, measured) = ([0.0; 3], [0.0; 3]);
                    }
                }
                px.copy_from_slice(&corrected);
                held.push(measured);
                if pass.post.is_some() && !covered && pass.black_outside {
                    black.push(i);
                }
            }
            if let Some(post) = pass.post {
                post.apply(first + j, row);
                for &i in &black {
                    row[3 * i..3 * i + 3].fill(0.0);
                }
            }
            finish.row(row, &held);
        }
        outside.fetch_add(missed, Ordering::Relaxed);
    });
    outside.into_inner()
}

/// Whether every position of the rectangle `[x, y, w, h]` samples inside the source of
/// `size`, for every channel.
fn covered(warp: &Warp, [x, y, w, h]: [f64; 4], size: [f64; 2], d: f64, a: f64) -> bool {
    let inside = |p: [f64; 2]| {
        (0..3).all(|c| {
            let s = warp.source_with(c, p, d, a);
            s[0] >= -0.5 && s[0] <= size[0] - 0.5 && s[1] >= -0.5 && s[1] <= size[1] - 0.5
        })
    };
    const EDGE: usize = 128;
    const INNER: usize = 24;
    // The whole boundary densely, then the interior (a strong curve can leave the source
    // inside the rectangle).
    let at = |i: usize, n: usize, from: f64, len: f64| from + (len - 1.0) * i as f64 / n as f64;
    (0..=EDGE).all(|i| {
        inside([at(i, EDGE, x, w), y])
            && inside([at(i, EDGE, x, w), y + h - 1.0])
            && inside([x, at(i, EDGE, y, h)])
            && inside([x + w - 1.0, at(i, EDGE, y, h)])
    }) && (1..INNER).all(|i| (1..INNER).all(|j| inside([at(i, INNER, x, w), at(j, INNER, y, h)])))
}

/// The destination position whose green source (with the distortion strength `d`) is `s`.
fn destination_of(warp: &Warp, s: [f64; 2], d: f64) -> [f64; 2] {
    if d == 1.0 {
        return warp.destination(s);
    }
    let mut p = s;
    for _ in 0..30 {
        let q = warp.source_with(1, p, d, 0.0);
        p = [p[0] + s[0] - q[0], p[1] + s[1] - q[1]];
    }
    p
}

/// The area to return for the uncorrected area `base` (`[x, y, w, h]` in the active area of
/// `size`).
pub(crate) fn output_area(
    warp: Option<&Warp>,
    base: [f64; 4],
    size: [f64; 2],
    policy: LensCrop,
    d: f64,
    a: f64,
    notes: &mut Vec<String>,
) -> [f64; 4] {
    let Some(warp) = warp else { return base };
    let [x, y, w, h] = base;
    match policy {
        LensCrop::PreserveCanvas => base,
        LensCrop::AutoCrop => {
            let scaled = |k: f64| {
                let (nw, nh) = ((w * k).floor(), (h * k).floor());
                [x + ((w - nw) / 2.0).floor(), y + ((h - nh) / 2.0).floor(), nw, nh]
            };
            if covered(warp, base, size, d, a) {
                return base;
            }
            let (mut lo, mut hi) = (0.5, 1.0);
            if !covered(warp, scaled(lo), size, d, a) {
                notes.push("auto crop: even half the area is not covered".to_string());
                return scaled(lo);
            }
            for _ in 0..14 {
                let mid = (lo + hi) / 2.0;
                if covered(warp, scaled(mid), size, d, a) { lo = mid } else { hi = mid }
            }
            scaled(lo)
        }
        LensCrop::ExpandCanvas => {
            const EDGE: usize = 128;
            let mut bounds = [x, y, x + w - 1.0, y + h - 1.0];
            for i in 0..=EDGE {
                let t = i as f64 / EDGE as f64;
                let (px, py) = (x + (w - 1.0) * t, y + (h - 1.0) * t);
                for s in [[px, y], [px, y + h - 1.0], [x, py], [x + w - 1.0, py]] {
                    let p = destination_of(warp, s, d);
                    if p.iter().all(|v| v.is_finite()) {
                        bounds = [bounds[0].min(p[0]), bounds[1].min(p[1]), bounds[2].max(p[0]), bounds[3].max(p[1])];
                    }
                }
            }
            // A quarter of the size on each side at most, whatever the model says.
            let x0 = bounds[0].floor().max(x - w / 4.0).floor();
            let y0 = bounds[1].floor().max(y - h / 4.0).floor();
            let x1 = bounds[2].ceil().min(x + w * 1.25).ceil();
            let y1 = bounds[3].ceil().min(y + h * 1.25).ceil();
            [x0, y0, x1 - x0 + 1.0, y1 - y0 + 1.0]
        }
    }
}

/// A plan that is a single pass over the camera image: at most one warp, gains before it
/// (applied at the source positions) and after it (at the destination positions), and pixel
/// opcodes working row by row, before it as long as no gain comes first, and after it. Such
/// plans are streamed ([`super::stream`]).
pub(crate) struct OnePass<'a> {
    pub warp: Option<&'a WarpStep>,
    /// The pixel opcodes ahead of the warp, in order: they run on the camera image as it is
    /// developed.
    pub pre: Vec<dng_opcodes::Opcode>,
    pub source_gains: Vec<Gain<'a>>,
    pub destination_gains: Vec<Gain<'a>>,
    /// The steps after the warp when pixel opcodes are among them; their gains are then not
    /// in `destination_gains`.
    pub after: &'a [PlanStep],
}

pub(crate) fn one_pass(plan: &Plan) -> Option<OnePass<'_>> {
    let mut warps = plan.steps.iter().enumerate().filter_map(|(i, s)| match s {
        PlanStep::Warp(w) => Some((i, w)),
        _ => None,
    });
    let warp = warps.next();
    if warps.next().is_some() {
        return None;
    }
    let at = warp.map_or(plan.steps.len(), |w| w.0);
    let tail = &plan.steps[(at + 1).min(plan.steps.len())..];
    let after: &[PlanStep] = if on_output(tail) { tail } else { &[] };
    let before = &plan.steps[..plan.steps.len() - after.len()];
    let mut source_gains = Vec::new();
    let mut destination_gains = Vec::new();
    let mut pre = Vec::new();
    for (i, step) in before.iter().enumerate() {
        match step {
            PlanStep::Gain(model, clamp, strength) => {
                let g = Gain { model, strength: *strength as f32, clamp: *clamp };
                if i < at { source_gains.push(g) } else { destination_gains.push(g) }
            }
            // Row-wise opcodes ahead of the warp go with the develop. A gain listed before them
            // is applied while sampling, after them: it would change their order.
            PlanStep::Opcodes(ops) if i < at && source_gains.is_empty() && ops.iter().all(|o| o.is_row_local()) => {
                pre.extend(ops.iter().cloned());
            }
            PlanStep::Opcodes(_) => return None,
            PlanStep::Warp(_) => {}
        }
    }
    Some(OnePass { warp: warp.map(|w| w.1), pre, source_gains, destination_gains, after })
}

/// The camera-space image after the steps before the final pass, and what that pass does.
pub(crate) struct Prepared<'a> {
    pub rgb: Vec<f32>,
    final_warp: Option<&'a WarpStep>,
    /// The steps after the final warp when pixel opcodes are among them (see [`Post`]).
    after: &'a [PlanStep],
    /// The size of the active area.
    active: (usize, usize),
    source_gains: Vec<Gain<'a>>,
    destination_gains: Vec<Gain<'a>>,
}

/// Run every step of `plan` that cannot be folded into the final pass over `rgb` (camera
/// values of the whole active area, `width x height` pixels, `step` active pixels each;
/// `active` is the area's size in pixels).
pub(crate) fn prepare<'a>(
    plan: &'a Plan,
    mut rgb: Vec<f32>,
    (width, height, step): (usize, usize, f64),
    active: (usize, usize),
    parallel: bool,
    notes: &mut Vec<String>,
) -> Prepared<'a> {
    let last_warp = plan.steps.iter().rposition(|s| matches!(s, PlanStep::Warp(_)));
    let (before, after) = match last_warp {
        Some(i) => (&plan.steps[..i], &plan.steps[i + 1..]),
        None => (&plan.steps[..], &plan.steps[..0]),
    };
    let final_warp = last_warp.and_then(|i| match &plan.steps[i] {
        PlanStep::Warp(w) => Some(w),
        _ => None,
    });
    // Trailing gains of the first part are applied while sampling, at the source positions.
    let tail = before.iter().rev().take_while(|s| matches!(s, PlanStep::Gain(..))).count();
    let (ordered, folded) = before.split_at(before.len() - tail);
    let gain = |s: &'a PlanStep| match s {
        PlanStep::Gain(model, clamp, strength) => Some(Gain { model, strength: *strength as f32, clamp: *clamp }),
        _ => None,
    };
    let opcodes = |ops: &[dng_opcodes::Opcode], rgb: &mut Vec<f32>| {
        let binning = step as usize;
        let rows = dng_opcodes::RowOps::binned(ops, width, 3, 0, active.0, active.1, 65535.0, binning);
        match rows {
            Some(rows) => par::for_each_row_chunk(rgb, width * 3, 16, parallel, |first, chunk| {
                for (j, row) in chunk.chunks_exact_mut(width * 3).enumerate() {
                    rows.apply((first + j) * binning, row);
                }
            }),
            // Repairs read neighbours: they only run at full resolution.
            None => {
                let mut image = PlaneImage {
                    data: rgb,
                    width,
                    height,
                    planes: 3,
                    stride: width,
                    x0: 0,
                    y0: 0,
                    full_width: width,
                    full_height: height,
                };
                dng_opcodes::apply(ops, &mut image, 1, 65535.0, parallel);
            }
        }
    };
    let canvas = Area { x: 0.0, y: 0.0, width, height, step };
    for s in ordered {
        match s {
            PlanStep::Opcodes(ops) => opcodes(ops, &mut rgb),
            PlanStep::Gain(..) => {
                let gains: Vec<Gain<'_>> = gain(s).into_iter().collect();
                let pass = Pass {
                    grid: None,
                    area: canvas,
                    source_gains: &gains,
                    destination_gains: &[],
                    resampling: plan.options.resampling,
                    black_outside: false,
                    post: None,
                };
                let mut out = vec![0f32; rgb.len()];
                render(Planes { rgb: &rgb, width, height, step }, &pass, &mut out, parallel, &|c, _| c);
                rgb = out;
            }
            PlanStep::Warp(w) => {
                let grid = w.grid(canvas, w.cell(canvas), parallel);
                let pass = Pass {
                    grid: Some(&grid),
                    area: canvas,
                    source_gains: &[],
                    destination_gains: &[],
                    resampling: plan.options.resampling,
                    black_outside: false,
                    post: None,
                };
                let mut out = vec![0f32; rgb.len()];
                render(Planes { rgb: &rgb, width, height, step }, &pass, &mut out, parallel, &|c, _| c);
                rgb = out;
            }
        }
    }
    // Pixel opcodes written after the warp work on the corrected image.
    let (after, destination_gains) = if on_output(after) {
        (after, Vec::new())
    } else {
        for s in after {
            if let PlanStep::Opcodes(ops) = s {
                // Repairs read neighbours, which a pass over output rows does not have.
                notes.push("DNG pixel opcodes listed after the warp were applied before it".to_string());
                opcodes(ops, &mut rgb);
            }
        }
        (&after[..0], after.iter().filter_map(gain).collect())
    };
    Prepared {
        rgb,
        final_warp,
        after,
        active,
        source_gains: folded.iter().filter_map(gain).collect(),
        destination_gains,
    }
}

/// Whether `steps` (those after the last warp) hold pixel opcodes that can all work on rows
/// of the corrected image.
fn on_output(steps: &[PlanStep]) -> bool {
    let mut any = false;
    let rows = steps.iter().all(|s| match s {
        PlanStep::Opcodes(ops) => {
            any = true;
            ops.iter().all(binnable)
        }
        _ => true,
    });
    any && rows
}

/// The steps after the warp, applied in order to each row of the corrected camera image
/// before colour.
pub(crate) struct Post<'a> {
    items: Vec<PostItem<'a>>,
    area: Area,
    /// The output columns inside the active area.
    columns: std::ops::Range<usize>,
    height: usize,
}

enum PostItem<'a> {
    Opcodes(dng_opcodes::RowOps<'a>),
    Gain(GainTable),
}

impl<'a> Post<'a> {
    /// `None` without steps. `active` is the size of the active area.
    pub(crate) fn new(plan: &Plan, steps: &'a [PlanStep], area: Area, active: (usize, usize)) -> Option<Self> {
        if steps.is_empty() {
            return None;
        }
        let binning = area.step as usize;
        // An expanded canvas reaches past the active area, where there are no opcodes.
        let first = (-area.x / area.step).ceil().max(0.0) as usize;
        let x0 = (area.x + first as f64 * area.step).max(0.0) as usize;
        let count = active.0.saturating_sub(x0).div_ceil(binning).min(area.width.saturating_sub(first));
        let columns = first.min(area.width)..first.min(area.width) + count;
        let items = steps
            .iter()
            .filter_map(|s| match s {
                PlanStep::Opcodes(ops) => {
                    dng_opcodes::RowOps::binned(ops, count, 3, x0, active.0, active.1, 65535.0, binning)
                        .filter(|r| !r.is_empty() && count > 0)
                        .map(PostItem::Opcodes)
                }
                PlanStep::Gain(model, clamp, strength) => Some(PostItem::Gain(GainTable::new(&Gain {
                    model,
                    strength: *strength as f32,
                    clamp: *clamp && !plan.keeps_above_white,
                }))),
                PlanStep::Warp(_) => None,
            })
            .collect();
        Some(Post { items, area, columns, height: active.1 })
    }

    /// Apply the steps to output row `j` (`area.width` interleaved pixels).
    pub(crate) fn apply(&self, j: usize, row: &mut [f32]) {
        let y = self.area.y + j as f64 * self.area.step;
        for item in &self.items {
            match item {
                PostItem::Opcodes(ops) => {
                    if y >= 0.0 && (y as usize) < self.height {
                        ops.apply(y as usize, &mut row[3 * self.columns.start..3 * self.columns.end]);
                    }
                }
                PostItem::Gain(g) => {
                    for (i, px) in row.chunks_exact_mut(3).enumerate() {
                        g.apply_pixel(px, self.area.position(i as f64, j as f64).map(|v| v as f32));
                    }
                }
            }
        }
    }
}

/// The final pass of a prepared correction over `area`.
pub(crate) fn finish_pass(
    plan: &Plan,
    prepared: &Prepared<'_>,
    (width, height, step): (usize, usize, f64),
    area: Area,
    out: &mut [f32],
    parallel: bool,
    finish: &impl Finish,
) -> u64 {
    // Without geometry the grid is the identity, which is only needed for shifted areas.
    let grid = prepared.final_warp.map(|w| w.grid(area, w.cell(area), parallel));
    let post = Post::new(plan, prepared.after, area, prepared.active);
    let pass = Pass {
        grid: grid.as_ref(),
        area,
        source_gains: &prepared.source_gains,
        destination_gains: &prepared.destination_gains,
        resampling: plan.options.resampling,
        black_outside: plan.options.crop == LensCrop::ExpandCanvas,
        post: post.as_ref(),
    };
    render(Planes { rgb: &prepared.rgb, width, height, step }, &pass, out, parallel, finish)
}

impl WarpStep {
    pub(super) fn cell(&self, area: Area) -> usize {
        cell_for(&self.warp, area, self.distortion, self.aberration)
    }

    pub(super) fn grid(&self, area: Area, cell: usize, parallel: bool) -> SamplingGrid {
        SamplingGrid::new(Some(&self.warp), area, self.distortion, self.aberration, cell, parallel)
    }
}

impl Plan {
    pub(crate) fn final_warp(&self) -> Option<&WarpStep> {
        self.steps.iter().rev().find_map(|s| match s {
            PlanStep::Warp(w) => Some(w),
            _ => None,
        })
    }

    /// [`output_area`] for the last warp of the plan.
    pub(super) fn output_area(
        &self,
        base: [f64; 4],
        size: [f64; 2],
        policy: LensCrop,
        notes: &mut Vec<String>,
    ) -> [f64; 4] {
        match self.final_warp() {
            Some(w) => output_area(Some(&w.warp), base, size, policy, w.distortion, w.aberration, notes),
            None => base,
        }
    }
}

/// An image corrected by [`correct_image`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct CorrectedImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Three interleaved linear channels.
    pub rgb: Vec<f32>,
    /// What was corrected.
    pub report: LensReport,
}

/// Apply the lens corrections of `raw` to an image you developed yourself: three linear
/// channels covering the whole active area, in sensor orientation, `width x height` being
/// the active area at full or half resolution. Aberration is only right when the channels
/// are still the camera's (before the colour matrix). The result covers the default crop,
/// as [`LensCorrectionOptions::crop`] adjusts it.
pub fn correct_image(
    raw: &FlashRaw<'_>,
    rgb: &[f32],
    width: u32,
    height: u32,
    options: &LensCorrectionOptions,
) -> Result<CorrectedImage> {
    options.validate()?;
    let info = raw.frame_info();
    let active = info.active_area;
    let (w, h) = (width as usize, height as usize);
    let step = if (width, height) == (active.width, active.height) {
        1.0
    } else if (width, height) == (active.width / 2, active.height / 2) {
        2.0
    } else {
        return Err(Error::InvalidArgument(format!(
            "the image must cover the active area ({}x{}, or half of it), not {width}x{height}",
            active.width, active.height
        )));
    };
    if w.checked_mul(h).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) || w == 0 || h == 0 {
        return Err(Error::InvalidArgument(format!("{width}x{height} needs three samples per pixel")));
    }
    let plan = super::plan(raw, options);
    let mut report = plan.report();
    let crop = info.crop;
    let base = [
        f64::from(crop.x.saturating_sub(active.x)),
        f64::from(crop.y.saturating_sub(active.y)),
        f64::from(crop.width),
        f64::from(crop.height),
    ];
    let size = [f64::from(active.width), f64::from(active.height)];
    let area = plan.output_area(base, size, options.crop, &mut report.notes);
    report.area = area.map(|v| v as i64);
    let area =
        Area { x: area[0], y: area[1], width: (area[2] / step) as usize, height: (area[3] / step) as usize, step };
    let full = (active.width as usize, active.height as usize);
    let prepared = prepare(&plan, rgb.to_vec(), (w, h, step), full, true, &mut report.notes);
    let mut out = vec![0f32; area.width * area.height * 3];
    report.invalid_pixels = finish_pass(&plan, &prepared, (w, h, step), area, &mut out, true, &|c, _| c);
    Ok(CorrectedImage { width: area.width as u32, height: area.height as u32, rgb: out, report })
}

impl FlashRaw<'_> {
    /// Source positions for the output `options` produce, every `cell` pixels, for
    /// resampling elsewhere (a shader, for instance). `None` when no geometric correction
    /// applies. Vignetting gains are in [`LensCorrections::model`](super::LensCorrections::model).
    pub fn lens_sampling_grid(&self, options: &LensCorrectionOptions, cell: u32) -> Option<SamplingGrid> {
        let plan = super::plan(self, options);
        let warp = plan.final_warp()?;
        let (active, crop) = (self.frame_info().active_area, self.frame_info().crop);
        let base = [
            f64::from(crop.x.saturating_sub(active.x)),
            f64::from(crop.y.saturating_sub(active.y)),
            f64::from(crop.width),
            f64::from(crop.height),
        ];
        let size = [f64::from(active.width), f64::from(active.height)];
        let a = plan.output_area(base, size, options.crop, &mut Vec::new());
        let area = Area { x: a[0], y: a[1], width: a[2] as usize, height: a[3] as usize, step: 1.0 };
        let cell = cell.clamp(1, 256) as usize;
        Some(warp.grid(area, cell, true))
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{ChannelWarp, GainFn, RadialFn};
    use super::*;

    fn warp(c: Vec<f64>) -> Warp {
        Warp {
            center: [63.5, 47.5],
            radius: 80.0,
            pixel_aspect: 1.0,
            channels: std::array::from_fn(|_| ChannelWarp::radial(RadialFn::Polynomial(c.clone()))),
        }
    }

    /// The weights against the definition in double precision, over the whole fraction.
    #[test]
    fn lanczos_weights_follow_the_definition() {
        let exact = |f: f64| {
            let one = |x: f64| {
                let p = std::f64::consts::PI * x;
                if x == 0.0 { 1.0 } else { 3.0 * p.sin() * (p / 3.0).sin() / (p * p) }
            };
            let w: [f64; 6] = std::array::from_fn(|i| one(f - (i as f64 - 2.0)));
            let sum: f64 = w.iter().sum();
            w.map(|v| v / sum)
        };
        let near_ends = (0..2000).flat_map(|i| {
            let d = i as f32 * 1e-6;
            [d, 1.0 - d]
        });
        let mut worst = 0.0f64;
        for f in (0..=100_000).map(|i| i as f32 / 100_000.0).chain(near_ends) {
            let mut got = [0.0; 6];
            lanczos3(f, &mut got);
            for (g, w) in got.iter().zip(exact(f64::from(f))) {
                worst = worst.max((f64::from(*g) - w).abs());
            }
        }
        // Within the weight taken as 1 below a ten-thousandth of a sample.
        assert!(worst < 5e-7, "{worst:e}");
    }

    #[test]
    fn opcodes_ahead_of_the_warp_stream_unless_order_or_neighbours_forbid_it() {
        use dng_opcodes::{Opcode, Region};
        let region = Region { top: 0, left: 0, bottom: 8, right: 8, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 };
        let scale = Opcode::ScalePerRow { region, scales: vec![0.5; 8] };
        let repair = Opcode::FixBadPixelsList { bayer_phase: 0, points: Vec::new(), rects: Vec::new() };
        let gain = RadialGain {
            center: [0.0, 0.0],
            radius: 10.0,
            pixel_aspect: 1.0,
            gain: GainFn::Polynomial(vec![1.0, 0.0, 0.1]),
        };
        let w = || PlanStep::Warp(WarpStep { warp: warp(vec![0.9]), distortion: 1.0, aberration: 1.0 });
        let plan = |steps: Vec<PlanStep>| Plan { steps, ..Plan::default() };
        let row_wise = || PlanStep::Opcodes(vec![scale.clone()]);
        let pre = |steps| one_pass(&plan(steps)).map(|p| p.pre.len());
        assert_eq!(pre(vec![row_wise(), w()]), Some(1));
        assert_eq!(pre(vec![w(), row_wise()]), Some(0));
        // A repair needs neighbours; a gain ahead of the opcodes would be reordered.
        assert_eq!(pre(vec![PlanStep::Opcodes(vec![repair.clone()]), w()]), None);
        assert_eq!(pre(vec![PlanStep::Opcodes(vec![scale.clone(), repair]), w()]), None);
        assert_eq!(pre(vec![PlanStep::Gain(gain.clone(), true, 1.0), row_wise(), w()]), None);
        assert_eq!(pre(vec![row_wise(), PlanStep::Gain(gain, true, 1.0), w()]), Some(1));
    }

    /// A smooth image whose value says where it was sampled.
    fn ramp(w: usize, h: usize) -> Vec<f32> {
        (0..w * h * 3)
            .map(|i| {
                let (p, c) = (i / 3, i % 3);
                let (x, y) = ((p % w) as f32, (p / w) as f32);
                [x, y, x + y][c] / 256.0
            })
            .collect()
    }

    fn area(width: usize, height: usize) -> Area {
        Area { x: 0.0, y: 0.0, width, height, step: 1.0 }
    }

    #[test]
    fn grid_matches_the_model() {
        // A strong moustache distortion on a three-megapixel image.
        let mut w = warp(vec![0.95, 0.0, -0.18, 0.0, 0.08]);
        (w.center, w.radius) = ([1023.5, 767.5], 1280.0);
        let g = SamplingGrid::new(Some(&w), area(2048, 1536), 1.0, 1.0, CELL, false);
        let mut worst: f64 = 0.0;
        for y in (0..1536).step_by(7) {
            for x in (0..2048).step_by(5) {
                let s = g.source(1, x as f32, y as f32);
                let m = w.source(1, [x as f64, y as f64]);
                worst = worst.max((f64::from(s[0]) - m[0]).hypot(f64::from(s[1]) - m[1]));
            }
        }
        assert!(worst < 0.05, "{worst}");
    }

    #[test]
    fn the_grid_is_finer_where_the_mapping_curves_more() {
        // A mild lens on a large image keeps the usual spacing; an extreme curve on a small
        // image does not.
        let mut mild = warp(vec![1.0, 0.0, -0.05]);
        (mild.center, mild.radius) = ([2559.5, 1919.5], 3200.0);
        assert_eq!(cell_for(&mild, area(5120, 3840), 1.0, 1.0), CELL);
        let mut strong = warp(vec![1.0, 0.0, -0.6, 0.0, 0.4]);
        (strong.center, strong.radius) = ([255.5, 191.5], 320.0);
        let cell = cell_for(&strong, area(512, 384), 1.0, 1.0);
        assert!(cell < CELL, "{cell}");
        let grid = SamplingGrid::new(Some(&strong), area(512, 384), 1.0, 1.0, cell, false);
        let fixed = SamplingGrid::new(Some(&strong), area(512, 384), 1.0, 1.0, CELL, false);
        let error = |g: &SamplingGrid| {
            let mut worst = 0.0f64;
            for y in (0..384).step_by(3) {
                for x in (0..512).step_by(3) {
                    let (s, m) = (g.source(1, x as f32, y as f32), strong.source(1, [x as f64, y as f64]));
                    worst = worst.max((f64::from(s[0]) - m[0]).hypot(f64::from(s[1]) - m[1]));
                }
            }
            worst
        };
        assert!(error(&grid) < 0.05 && error(&grid) < error(&fixed), "{} {}", error(&grid), error(&fixed));
    }

    #[test]
    fn resampling_reproduces_ramps_and_identity() {
        let (w, h) = (128usize, 96usize);
        let rgb = ramp(w, h);
        let src = Planes { rgb: &rgb, width: w, height: h, step: 1.0 };
        let identity = warp(vec![1.0]);
        let shrink = warp(vec![0.9]);
        for kind in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
            for (model, scale) in [(&identity, 1.0), (&shrink, 0.9)] {
                let grid = SamplingGrid::new(Some(model), area(w, h), 1.0, 1.0, CELL, false);
                let pass = Pass {
                    grid: Some(&grid),
                    area: area(w, h),
                    source_gains: &[],
                    destination_gains: &[],
                    resampling: kind,
                    black_outside: false,
                    post: None,
                };
                let mut out = vec![0f32; w * h * 3];
                let missed = render(src, &pass, &mut out, true, &|c, _| c);
                assert_eq!(missed, 0);
                for y in 8..h - 8 {
                    for x in 8..w - 8 {
                        let sx = 63.5 + (x as f64 - 63.5) * scale;
                        let sy = 47.5 + (y as f64 - 47.5) * scale;
                        let p = &out[(y * w + x) * 3..][..3];
                        let tolerance = if kind == Resampling::Lanczos3 { 3e-3 } else { 1e-4 };
                        assert!((p[0] as f64 - sx / 256.0).abs() < tolerance, "{kind:?} {x},{y}");
                        assert!((p[1] as f64 - sy / 256.0).abs() < tolerance, "{kind:?} {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn gains_apply_at_the_source_and_keep_the_measured_value() {
        let (w, h) = (16usize, 16usize);
        let rgb = vec![0.4f32; w * h * 3];
        let model = RadialGain {
            center: [7.5, 7.5],
            radius: 7.5,
            pixel_aspect: 1.0,
            gain: GainFn::Polynomial(vec![1.0, 0.0, 4.0]),
        };
        let gains = [Gain { model: &model, strength: 0.5, clamp: false }];
        let pass = Pass {
            grid: None,
            area: area(w, h),
            source_gains: &gains,
            destination_gains: &[],
            resampling: Resampling::Bilinear,
            black_outside: false,
            post: None,
        };
        let mut out = vec![0f32; w * h * 3];
        render(
            Planes { rgb: &rgb, width: w, height: h, step: 1.0 },
            &pass,
            &mut out,
            false,
            &|c: [f32; 3], m: [f32; 3]| [c[0], m[0], 0.0],
        );
        // At (15, 7): r^2 = 1 + (0.5 / 7.5)^2, gain 1 + 4 r^2, half applied.
        let r2 = 1.0 + (0.5f32 / 7.5).powi(2);
        let at = &out[(7 * w + 15) * 3..][..2];
        assert!((at[0] - 0.4 * (1.0 + 2.0 * r2)).abs() < 1e-5);
        assert_eq!(at[1], 0.4);
    }

    #[test]
    fn output_areas() {
        let size = [128.0, 96.0];
        let base = [0.0, 0.0, 128.0, 96.0];
        let mut notes = Vec::new();
        // Pincushion correction reaches outside the source.
        let w = warp(vec![1.0, 0.0, 0.1]);
        let keep = output_area(Some(&w), base, size, LensCrop::PreserveCanvas, 1.0, 1.0, &mut notes);
        assert_eq!(keep, base);
        let auto = output_area(Some(&w), base, size, LensCrop::AutoCrop, 1.0, 1.0, &mut notes);
        assert!(auto[2] < 128.0 && auto[2] > 100.0 && covered(&w, auto, size, 1.0, 1.0));
        assert!((auto[2] / auto[3] - 4.0 / 3.0).abs() < 0.02);
        // A barrel correction fills the canvas and has more to show around it.
        let b = warp(vec![1.0, 0.0, -0.1]);
        assert_eq!(output_area(Some(&b), base, size, LensCrop::AutoCrop, 1.0, 1.0, &mut notes), base);
        let wide = output_area(Some(&b), base, size, LensCrop::ExpandCanvas, 1.0, 1.0, &mut notes);
        assert!(wide[0] < -3.0 && wide[2] > 134.0);
        // The expanded canvas holds the corners of the source.
        let corner = b.destination([0.0, 0.0]);
        assert!(corner[0] >= wide[0] - 0.5 && corner[1] >= wide[1] - 0.5);
        assert!(notes.is_empty());
    }
}
