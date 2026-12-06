//! Reconstruction of clipped channels ([`crate::Highlights::Reconstruct`]) from the colour
//! around them.
//!
//! Clipping is judged on the sensor data, before white balance: a sample is clipped at or
//! above 99 % of the level its channel actually saturates at (the highest value it reaches,
//! when that is near the white level), or from where its values pile up below that, on sensors
//! that saturate over a spread of levels. A channel of a developed pixel counts as clipped when
//! its 2x2 (Bayer) or 3x3 (X-Trans) cell or a neighbouring one holds such a sample and the
//! demosaiced value is near saturation.
//!
//! A clipped channel `k` is predicted from each channel `j` of the same pixel that is not:
//! `log k = log j + log(k / j)`, in white balanced values, where the ratio comes from the
//! unclipped surroundings. For each channel pair the ratios are collected over blocks of
//! cells, weighted towards bright unclipped cells (their colour says most about the
//! highlight next to them), and the gaps are filled from coarser averages (a push-pull
//! pyramid), so that every position takes the ratio of the nearest areas that have one.
//!
//! With two channels left, the prediction counts only as far as their ratio agrees with the
//! surroundings: a surface unlike its neighbours keeps its clipped value. The prediction only
//! raises a channel. Where that leaves a clipped channel below another channel above white,
//! and the surroundings do not explain the pixel (or predict a clipped channel below the level
//! it saturated at), it takes plain clipping instead, which keeps such pixels from turning into
//! coloured speckles. Where no channel of the pixel is left, or the frame offers no ratio at
//! all, there is no colour to rebuild and the pixel turns neutral.

use crate::process::{Kernel, normalizer};
use flashraw_core::{FrameInfo, PixelData, RawImage, SensorLayout, par};
use std::sync::atomic::{AtomicBool, Ordering};

/// A sample at or above this share of its channel's saturation level is clipped.
const CLIPPED: f32 = 0.99;
/// A channel whose observed maximum is below this never saturated: the white level stands.
const SATURATES: f32 = 0.95;
/// Some sensors (phones among them) saturate over a spread of levels below white instead of
/// at one: the level where values start to pile up is searched from here up, in steps of
/// [`BIN`], and is a step holding at least [`PILE`] times as many cells as the one before.
const PILE_FROM: f32 = 0.93;
const BIN: f32 = 0.005;
const PILE: u32 = 4;
/// A demosaiced value below this share of the clipping level is not treated as clipped where
/// its own cell has a clipped sample (the interpolation next to it).
const NEAR: f32 = 0.75;
/// The same where only a neighbouring cell has one: the value itself has to be at saturation.
const NEXT_DOOR: f32 = 0.97;
/// A prediction this far (in natural log units) below the level the channel saturated at is
/// still taken for noise or an uneven surface; further below, it contradicts the sensor.
const CONTRADICTION: f32 = 0.5;
/// How far (in natural log units) the surroundings' ratio of the two unclipped channels may be
/// from the pixel's own before their prediction of the third is mistrusted: at 0.7 apart (a
/// factor of two) it counts for about a third.
const AGREEMENT: f32 = 0.7;
/// The most a prediction raises a channel above its clipped value. A higher cap measured no
/// better (simulated clipping on 27 real frames), and the further above white a pixel goes,
/// the more its detail is compressed when it is brought back into range.
const HEADROOM: f32 = 2.0;
/// The channel pairs whose ratios are collected: `log(first / second)`.
const PAIRS: [(usize, usize); 3] = [(0, 1), (2, 1), (0, 2)];

/// One level of the ratio pyramid, or the filled field.
#[derive(Debug, Clone)]
struct Grid {
    width: usize,
    height: usize,
    values: Vec<f32>,
    weights: Vec<f32>,
}

impl Grid {
    fn empty(width: usize, height: usize) -> Self {
        Grid { width, height, values: vec![0.0; width * height], weights: vec![0.0; width * height] }
    }

    /// The bilinear value at continuous grid position `(x, y)`.
    #[inline]
    fn sample(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.width - 1) as f32);
        let y = y.clamp(0.0, (self.height - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: usize, y: usize| self.values[y * self.width + x];
        let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * fx;
        let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * fx;
        top + (bottom - top) * fy
    }

    /// Fill the positions of little weight from coarser averages. `false` when the whole grid
    /// has no weight.
    fn fill(&mut self) -> bool {
        if self.width <= 1 || self.height <= 1 {
            let total: f32 = self.weights.iter().sum();
            let mean = self.values.iter().zip(&self.weights).map(|(v, w)| v * w).sum::<f32>() / total.max(1e-12);
            self.values.iter_mut().for_each(|v| *v = mean);
            return total > 0.0;
        }
        let mut coarse = Grid::empty(self.width.div_ceil(2), self.height.div_ceil(2));
        for y in 0..self.height {
            for x in 0..self.width {
                let (i, c) = (y * self.width + x, (y / 2) * coarse.width + x / 2);
                coarse.values[c] += self.values[i] * self.weights[i];
                coarse.weights[c] += self.weights[i];
            }
        }
        for (v, w) in coarse.values.iter_mut().zip(&mut coarse.weights) {
            *v /= w.max(1e-12);
            *w = w.min(1.0);
        }
        let any = coarse.fill();
        for y in 0..self.height {
            for x in 0..self.width {
                let i = y * self.width + x;
                let up = coarse.sample((x as f32 + 0.5) / 2.0 - 0.5, (y as f32 + 0.5) / 2.0 - 0.5);
                let keep = self.weights[i].clamp(0.0, 1.0);
                self.values[i] = keep * self.values[i] + (1.0 - keep) * up;
            }
        }
        any
    }
}

/// The clipped cells of one frame and the colour ratios around them.
#[derive(Debug)]
pub(crate) struct ClipField {
    /// Sensor pixels per cell side, and cells per ratio block side.
    cell: usize,
    block: usize,
    cells_wide: usize,
    cells_high: usize,
    /// Per cell: bit `c` set when channel `c` has a clipped sample here or next door (low
    /// bits), and, shifted by 4, here.
    clipped: Vec<u8>,
    /// Normalised level from which each channel counts as clipped.
    level: [f32; 3],
    wb: [f32; 3],
    /// `log` ratios of [`PAIRS`] per block; `None` for a pair the frame never shows.
    ratios: [Option<Grid>; 3],
}

/// Normalised values of one cell: per channel the mean and the maximum.
#[derive(Clone, Copy, Default)]
struct Cell {
    mean: [f32; 3],
    max: [f32; 3],
}

/// Counts of the cells' maxima per channel, from one bin below [`PILE_FROM`] up to white.
#[derive(Clone, Default)]
struct Bins([[u32; 16]; 3]);

impl Bins {
    fn add(&mut self, c: &Cell) {
        let first = PILE_FROM - BIN;
        for (bins, max) in self.0.iter_mut().zip(c.max) {
            let at = (max - first) / BIN;
            if (0.0..bins.len() as f32).contains(&at) {
                bins[at as usize] += 1;
            }
        }
    }

    fn merge(&mut self, other: &Bins) {
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
        }
    }

    /// Where channel `k` of `cells` cells starts piling up below the clipping level.
    fn pile_up(&self, k: usize, cells: usize) -> Option<f32> {
        let first = PILE_FROM - BIN;
        let bins = &self.0[k];
        let enough = (cells / 50_000).max(100) as u32;
        (1..bins.len())
            .find(|&i| bins[i] >= enough && bins[i] >= PILE * bins[i - 1])
            .map(|i| first + i as f32 * BIN)
            .filter(|&level| level < CLIPPED)
    }
}

/// No sample below this can count as clipped: saturation levels are at least
/// [`CLIPPED`] x [`SATURATES`] (0.9405) and a pile-up starts at [`PILE_FROM`] or above.
const FIRST_CLIPPABLE: f32 = PILE_FROM - BIN;

/// Whether any of the frame's normalised values reaches `threshold`: stops at the first.
fn reaches(normalize: &Kernel<'_>, width: usize, height: usize, threshold: f32) -> bool {
    let found = AtomicBool::new(false);
    par::for_each_index(height.div_ceil(16), true, |chunk| {
        let mut row = vec![0f32; width];
        for y in chunk * 16..(chunk * 16 + 16).min(height) {
            if found.load(Ordering::Relaxed) {
                return;
            }
            normalize.normalize_row(y, &mut row);
            if row.iter().any(|&v| v >= threshold) {
                found.store(true, Ordering::Relaxed);
            }
        }
    });
    found.into_inner()
}

impl ClipField {
    /// The field of a frame balanced with `wb`, `None` for data it does not cover (four-colour
    /// and other mosaics, camera-balanced and Foveon data).
    pub(crate) fn new(img: &RawImage, info: &FrameInfo, origin: (u32, u32), wb: [f32; 4]) -> Option<Self> {
        if info.white_balance_applied || info.layout == SensorLayout::Foveon {
            return None;
        }
        let (w, h, cpp) = (img.width as usize, img.height as usize, img.cpp as usize);
        // Cells of a mosaic hold every colour; linear data has them in every pixel.
        let (cell, period) = match info.cfa {
            Some(c) if cpp == 1 && c.four_colour_order().is_none() => match (c.width(), c.height()) {
                (2, 2) => (2, Some(c)),
                (6, 6) => (3, Some(c)),
                _ => return None,
            },
            None if cpp == 3 && matches!(img.data, PixelData::U16(_) | PixelData::F32(_)) => (1, None),
            _ => return None,
        };
        let (cw, ch) = (w / cell, h / cell);
        if cw < 2 || ch < 2 {
            return None;
        }
        let normalize = normalizer(img, info, origin);
        // Nothing near white: nothing clipped. An empty field, without any allocation.
        if !reaches(&normalize, w * cpp, h, FIRST_CLIPPABLE) {
            let ratios = [None, None, None];
            let wb = [wb[0], wb[1], wb[2]];
            let level = [CLIPPED; 3];
            return Some(ClipField {
                cell,
                block: 4,
                cells_wide: cw,
                cells_high: ch,
                clipped: Vec::new(),
                level,
                wb,
                ratios,
            });
        }
        let chan = normalize.channel_of();
        let (ox, oy) = (origin.0 as usize, origin.1 as usize);
        let mut cells = vec![Cell::default(); cw * ch];
        par::for_each_row_chunk(&mut cells, cw, 8, true, |first, chunk| {
            let mut row = vec![0f32; w * cpp];
            for (j, out) in chunk.chunks_exact_mut(cw).enumerate() {
                let mut sums = vec![([0f32; 3], [0u32; 3], [0f32; 3]); cw];
                for dy in 0..cell {
                    let y = (first + j) * cell + dy;
                    normalize.normalize_row(y, &mut row);
                    // The colours of this row's columns, which repeat every pattern width
                    // (2 or 6; both divide 6). 3 and above: not a colour counted here.
                    let colours: [usize; 6] = std::array::from_fn(|i| {
                        period.map_or(0, |p| chan[p.color_at(i + ox, y + oy) as usize] as usize)
                    });
                    let mut phase = 0;
                    for (x, (sum, n, max)) in sums.iter_mut().enumerate() {
                        for dx in 0..cell {
                            let col = x * cell + dx;
                            let mut add = |c: usize, v: f32| {
                                sum[c] += v;
                                n[c] += 1;
                                max[c] = max[c].max(v);
                            };
                            match period {
                                Some(_) => {
                                    let c = colours[phase];
                                    if c < 3 {
                                        add(c, row[col]);
                                    }
                                    phase = if phase == 5 { 0 } else { phase + 1 };
                                }
                                None => (0..3).for_each(|c| add(c, row[col * 3 + c])),
                            }
                        }
                    }
                }
                for (o, (sum, n, max)) in out.iter_mut().zip(sums) {
                    o.mean = std::array::from_fn(|c| sum[c] / n[c].max(1) as f32);
                    o.max = max;
                }
            }
        });
        // Per channel, the highest value and how the cells' maxima are spread near white.
        let parts: Vec<([f32; 3], Bins)> = par::map(cells.chunks(cw * 64).collect(), true, |cells: &[Cell]| {
            let (mut max, mut bins) = ([0f32; 3], Bins::default());
            for c in cells {
                max = std::array::from_fn(|k| max[k].max(c.max[k]));
                bins.add(c);
            }
            (max, bins)
        });
        let (observed, bins) = parts.iter().fold(([0f32; 3], Bins::default()), |(max, mut bins), (m, b)| {
            bins.merge(b);
            (std::array::from_fn(|k| max[k].max(m[k])), bins)
        });
        let level: [f32; 3] = std::array::from_fn(|k| {
            let seen = CLIPPED * observed[k].clamp(SATURATES, 1.0);
            bins.pile_up(k, cells.len()).map_or(seen, |p| p.min(seen))
        });
        let mut own = vec![0u8; cw * ch];
        par::for_each_row_chunk(&mut own, cw, 64, true, |first, rows| {
            for (o, c) in rows.iter_mut().zip(&cells[first * cw..]) {
                *o = (0..3).fold(0u8, |bits, k| bits | (u8::from(c.max[k] >= level[k]) << k));
            }
        });
        let wb = [wb[0], wb[1], wb[2]];
        let mut clipped = vec![0u8; cw * ch];
        // Blocks of about eight sensor pixels.
        let block = if cell == 3 { 2 } else { 4 };
        // Nothing clipped: nothing to rebuild, and no ratios to collect.
        if own.iter().all(|&bits| bits == 0) {
            let ratios = [None, None, None];
            return Some(ClipField { cell, block, cells_wide: cw, cells_high: ch, clipped, level, wb, ratios });
        }
        par::for_each_row_chunk(&mut clipped, cw, 64, true, |first, rows| {
            for (j, row) in rows.chunks_exact_mut(cw).enumerate() {
                let y = first + j;
                // The cells within one step in each direction: the rows above and below
                // joined, then each cell with its left and right neighbours.
                let rows = [y.saturating_sub(1), y, (y + 1).min(ch - 1)];
                let above_below = |x: usize| rows.iter().fold(0u8, |bits, &r| bits | own[r * cw + x]);
                let mut column = above_below(0);
                let mut next = above_below(1.min(cw - 1));
                let mut left = 0;
                for (x, out) in row.iter_mut().enumerate() {
                    let near = left | column | next;
                    *out = near | (own[y * cw + x] << 4);
                    left = column;
                    column = next;
                    next = if x + 2 < cw { above_below(x + 2) } else { 0 };
                }
            }
        });
        // The brightness of the brightest unclipped content, for the weights.
        let top = wb.iter().copied().fold(1.0f32, f32::max);
        let histograms: Vec<Vec<u32>> = par::map(
            own.chunks(cw * 64).zip(cells.chunks(cw * 64)).collect(),
            true,
            |(own, cells): (&[u8], &[Cell])| {
                let mut histogram = vec![0u32; 1024];
                for (c, _) in cells.iter().zip(own).filter(|(_, bits)| **bits == 0) {
                    let v = (0..3).map(|k| c.mean[k] * wb[k]).fold(0.0f32, f32::max);
                    histogram[((v / top).clamp(0.0, 1.0) * 1023.0) as usize] += 1;
                }
                histogram
            },
        );
        let mut histogram = vec![0u32; 1024];
        for h in &histograms {
            histogram.iter_mut().zip(h).for_each(|(a, b)| *a += b);
        }
        let counted: u32 = histogram.iter().sum();
        let mut seen = 0;
        let bright = histogram
            .iter()
            .position(|&n| {
                seen += n;
                seen * 100 >= counted * 99
            })
            .map_or(1.0, |bin| (bin as f32 + 0.5) / 1023.0 * top)
            .max(1e-3);
        let (bw, bh) = (cw.div_ceil(block), ch.div_ceil(block));
        // Per block, `(sum, weight)` of each pair, a row of blocks at a time.
        let mut sums = vec![[(0f32, 0f32); 3]; bw * bh];
        par::for_each_row_chunk(&mut sums, bw, 8, true, |first, rows| {
            for (j, row) in rows.chunks_exact_mut(bw).enumerate() {
                let by = first + j;
                for y in by * block..((by + 1) * block).min(ch) {
                    for x in 0..cw {
                        let (c, bits) = (&cells[y * cw + x], own[y * cw + x]);
                        // Each channel's balanced mean and its logarithm, once for the pairs
                        // it is in.
                        let mut balanced = [0f32; 3];
                        let mut log = [0f32; 3];
                        for k in 0..3 {
                            if bits & (1 << k) == 0 && c.mean[k] > 0.02 {
                                balanced[k] = c.mean[k] * wb[k];
                                log[k] = balanced[k].ln();
                            }
                        }
                        for (&(i, j), sum) in PAIRS.iter().zip(&mut row[x / block]) {
                            if bits & ((1 << i) | (1 << j)) != 0 || c.mean[i] <= 0.02 || c.mean[j] <= 0.02 {
                                continue;
                            }
                            let weight = (balanced[i].min(balanced[j]) / bright).clamp(0.0, 1.0).powi(2);
                            sum.0 += (log[i] - log[j]) * weight;
                            sum.1 += weight;
                        }
                    }
                }
            }
        });
        let ratios: Vec<Option<Grid>> = par::map(vec![0usize, 1, 2], true, |pair| {
            let mut grid = Grid::empty(bw, bh);
            for ((v, w), sum) in grid.values.iter_mut().zip(&mut grid.weights).zip(&sums) {
                let (value, weight) = sum[pair];
                *v = value / weight.max(1e-12);
                *w = weight / block as f32;
            }
            grid.fill().then_some(grid)
        });
        let ratios: [Option<Grid>; 3] = ratios.try_into().ok()?;
        Some(ClipField { cell, block, cells_wide: cw, cells_high: ch, clipped, level, wb, ratios })
    }

    /// Whether [`ClipField::new`] gives a field for data of this kind and size.
    #[cfg(feature = "gpu")]
    pub(crate) fn covers(info: &FrameInfo, width: u32, height: u32) -> bool {
        let cell = match info.cfa {
            _ if info.white_balance_applied || info.layout == SensorLayout::Foveon => return false,
            Some(c) if info.cpp == 1 && c.four_colour_order().is_none() => match (c.width(), c.height()) {
                (2, 2) => 2,
                (6, 6) => 3,
                _ => return false,
            },
            None if info.cpp == 3 => 1,
            _ => return false,
        };
        width / cell >= 2 && height / cell >= 2
    }

    /// The field for the GPU kernels.
    #[cfg(feature = "gpu")]
    pub(crate) fn gpu(&self) -> flashraw_gpu::ReconSpec<'_> {
        let grid = self.ratios.iter().flatten().next().map_or([0, 0], |g| [g.width as u32, g.height as u32]);
        flashraw_gpu::ReconSpec {
            cell: self.cell as u32,
            block: self.block as u32,
            cells: [self.cells_wide as u32, self.cells_high as u32],
            clipped: &self.clipped,
            level: self.level,
            wb: self.wb,
            grid,
            ratios: std::array::from_fn(|i| self.ratios[i].as_ref().map(|g| g.values.as_slice())),
        }
    }

    /// Rebuild the clipped channels of the demosaiced camera values `cam` (not white
    /// balanced) of the pixel at `(x, y)` of the frame.
    #[inline]
    pub(crate) fn apply(&self, x: usize, y: usize, cam: &mut [f32; 3]) {
        let cx = (x / self.cell).min(self.cells_wide - 1);
        let cy = (y / self.cell).min(self.cells_high - 1);
        // (Empty when no sample of the frame is near white.)
        let bits = self.clipped.get(cy * self.cells_wide + cx).copied().unwrap_or(0);
        if bits == 0 {
            return;
        }
        let clipped: [bool; 3] = std::array::from_fn(|k| {
            let at = if bits & (16 << k) != 0 { NEAR } else { NEXT_DOOR };
            bits & (1 << k) != 0 && cam[k] >= at * self.level[k]
        });
        if clipped == [false; 3] {
            return;
        }
        // Channels to predict from: the others.
        let source: [bool; 3] = std::array::from_fn(|k| !clipped[k] && cam[k] > 0.0);
        let balanced: [f32; 3] = std::array::from_fn(|k| cam[k] * self.wb[k]);
        let scale = 1.0 / (self.block * self.cell) as f32;
        let (gx, gy) = ((x as f32 + 0.5) * scale - 0.5, (y as f32 + 0.5) * scale - 0.5);
        // log(k / j) around the pixel, from whichever way round the pair was collected.
        let around = |k: usize, j: usize| {
            PAIRS.iter().zip(&self.ratios).find_map(|(&(a, b), grid)| {
                let grid = grid.as_ref()?;
                if (a, b) == (k, j) {
                    Some(grid.sample(gx, gy))
                } else if (a, b) == (j, k) {
                    Some(-grid.sample(gx, gy))
                } else {
                    None
                }
            })
        };
        let mut out = balanced;
        let mut unknown = false;
        // The least believable of the predictions.
        let mut least = 1.0f32;
        for k in 0..3 {
            if !clipped[k] {
                continue;
            }
            let (mut sum, mut n) = (0.0, 0);
            for j in 0..3 {
                if let Some(r) = around(k, j).filter(|_| j != k && source[j]) {
                    sum += balanced[j].max(1e-6).ln() + r;
                    n += 1;
                }
            }
            if n == 0 {
                unknown = true;
                continue;
            }
            let mut predicted = sum / n as f32;
            let clipped_value = balanced[k].max(1e-6).ln();
            let doubt = |miss: f32| (-(miss / AGREEMENT) * (miss / AGREEMENT)).exp();
            // A prediction below the level the sensor saturated at contradicts the sensor.
            let mut trust = doubt((clipped_value - predicted - CONTRADICTION).max(0.0));
            // With two channels left, compare them with their surroundings: where they differ,
            // this is another surface, and its clipped channel is not what lies around it.
            let (a, b) = ((k + 1) % 3, (k + 2) % 3);
            if source[a] && source[b] {
                if let Some(expected) = around(a, b) {
                    let miss = (balanced[a].max(1e-6).ln() - balanced[b].max(1e-6).ln()) - expected;
                    let agreement = doubt(miss);
                    predicted = clipped_value + (predicted - clipped_value) * agreement;
                    trust *= agreement;
                }
            }
            out[k] = predicted.exp().clamp(balanced[k], balanced[k].max(1e-6) * HEADROOM);
            least = least.min(trust);
        }
        // Clipped channels bound each other: balanced saturation points differ widely (red's
        // is often over twice green's), and a channel at or above its own bounds the other by
        // their ratio around the pixel.
        let before = out;
        for k in (0..3).filter(|&k| clipped[k] && !unknown) {
            for j in (0..3).filter(|&j| j != k && clipped[j]) {
                if let Some(r) = around(k, j) {
                    let bound = (before[j].max(1e-6).ln() + r).exp();
                    out[k] = out[k].max(bound.min(balanced[k].max(1e-6) * HEADROOM));
                }
            }
        }
        // Where a clipped channel ends below another one above white, the colour of the result
        // rests on the predictions: a channel stuck at its saturation next to a much higher
        // one turns the pixel into a coloured speckle. Believe them only as far as they hold.
        let top = out[0].max(out[1]).max(out[2]);
        let exposed = top > 1.0 && (0..3).any(|k| clipped[k] && out[k] < top);
        let believed = if exposed { ((least - 0.1) / 0.4).clamp(0.0, 1.0) } else { 1.0 };
        if believed < 1.0 {
            // As far as it is not believed, render the pixel as plain clipping would.
            for k in 0..3 {
                let plain = balanced[k].min(1.0);
                out[k] = plain + (out[k] - plain) * believed;
            }
        }
        if unknown {
            // No colour to rebuild: white at the brightest channel.
            let top = out[0].max(out[1]).max(out[2]);
            out = [top; 3];
        }
        for k in 0..3 {
            // Channels left as they were keep their exact value.
            if out[k] != balanced[k] {
                cam[k] = out[k] / self.wb[k].max(1e-6);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flashraw_core::{BlackLevel, CfaPattern, Limits, WhiteLevel};

    /// An RGGB mosaic of the balanced colour `rgb(x, y)` for white balance `wb`, saturating at
    /// 4000.
    fn mosaic(w: u32, h: u32, wb: [f32; 3], rgb: impl Fn(usize, usize) -> [f32; 3]) -> (RawImage, FrameInfo) {
        let mut img = RawImage::new_u16(w, h, 1, &Limits::default()).unwrap();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let c = [[0, 1], [1, 2]][y % 2][x % 2];
                let v = rgb(x, y)[c] / wb[c];
                img.u16_mut()[y * w as usize + x] = (v * 4000.0).min(4000.0) as u16;
            }
        }
        let mut info = FrameInfo::new(w, h, 12);
        info.cfa = Some(CfaPattern::RGGB);
        info.black_level = BlackLevel::uniform(0.0);
        info.white_level = WhiteLevel::uniform(4000);
        (img, info)
    }

    const WB: [f32; 3] = [2.0, 1.0, 1.5];

    /// A yellow patch whose green is clipped in the middle takes the colour of its own rim,
    /// not that of the blue half of the frame.
    #[test]
    fn clipped_channels_take_the_colour_around_them() {
        // Balanced: yellow (r, g, b) = t (1.2, 1.1, 0.3) rising towards the patch's middle,
        // blue (0.2, 0.3, 0.6) on the right.
        let scene = |x: usize, y: usize| {
            if x >= 128 {
                return [0.2, 0.3, 0.6];
            }
            let d = ((x as f32 - 64.0).hypot(y as f32 - 64.0) / 48.0).min(1.0);
            let t = 1.1 - 0.5 * d;
            [1.2 * t, 1.1 * t, 0.3 * t]
        };
        let (img, info) = mosaic(256, 128, WB, scene);
        let field = ClipField::new(&img, &info, (0, 0), [2.0, 1.0, 1.5, 1.0]).unwrap();
        // The middle: green saturated (1.21 balanced is above its clipping level of 1).
        let truth = scene(64, 64);
        let mut cam = [truth[0] / WB[0], 1.0, truth[2] / WB[2]];
        field.apply(64, 64, &mut cam);
        let green = cam[1] * WB[1];
        assert!((green / truth[1] - 1.0).abs() < 0.05, "green {green}, truth {}", truth[1]);
        assert_eq!((cam[0], cam[2]), (truth[0] / WB[0], truth[2] / WB[2]));
        // Unclipped pixels are not touched, clipped values near them or not.
        let mut blue = [0.1, 0.3, 0.4];
        field.apply(200, 64, &mut blue);
        assert_eq!(blue, [0.1, 0.3, 0.4]);
    }

    /// With every channel clipped there is nothing to say about the colour: neutral.
    #[test]
    fn fully_clipped_pixels_turn_neutral() {
        let (img, info) = mosaic(64, 64, WB, |x, _| if x < 32 { [3.0, 3.0, 3.0] } else { [0.5, 0.4, 0.3] });
        let field = ClipField::new(&img, &info, (0, 0), [2.0, 1.0, 1.5, 1.0]).unwrap();
        let mut cam = [1.0, 1.0, 1.0];
        field.apply(8, 8, &mut cam);
        let balanced = [cam[0] * WB[0], cam[1] * WB[1], cam[2] * WB[2]];
        assert!(balanced.iter().all(|v| (v - 2.0).abs() < 1e-5), "{balanced:?}");
    }

    /// A channel that saturates below the white level is judged at the level it reaches.
    #[test]
    fn saturation_is_what_the_channel_reaches() {
        let (mut img, info) = mosaic(64, 64, WB, |x, _| if x < 32 { [3.0, 3.0, 3.0] } else { [0.5, 0.4, 0.3] });
        // Green tops out at 3940 of 4000.
        for (i, v) in img.u16_mut().iter_mut().enumerate() {
            let (x, y) = (i % 64, i / 64);
            if (x + y) % 2 == 1 {
                *v = (*v).min(3940);
            }
        }
        let field = ClipField::new(&img, &info, (0, 0), [2.0, 1.0, 1.5, 1.0]).unwrap();
        assert!(field.level[1] < 0.98 && field.level[0] == 0.99, "{:?}", field.level);
        assert!(field.clipped[0] & (16 << 1) != 0);
    }
}
