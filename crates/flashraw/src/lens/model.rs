//! The mathematical form every maker's calibration is translated into.
//!
//! Conventions, for all makers:
//!
//! * positions are pixel positions of the **active area** at full resolution, pixel centres
//!   at integer coordinates, x to the right and y down, before any orientation is applied;
//! * warps map **destination to source**: for a pixel of the corrected image they give the
//!   position to sample in the image as captured;
//! * a radius is normalised by [`Warp::radius`] (1.0 is that many pixels from the centre);
//! * gains multiply linear values at the **source** position (they describe the image as
//!   captured).

/// A radial multiplier `F(r)`: the offset from the centre is multiplied by it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RadialFn {
    /// `F = 1`.
    Identity,
    /// `F(r) = c[0] + c[1] r + c[2] r^2 + ...`.
    Polynomial(Vec<f64>),
    /// `F(r) = 1 / (c[0] + c[1] r + c[2] r^2 + ...)`.
    Reciprocal(Vec<f64>),
    /// The DNG fisheye model: with `t = atan(r)`,
    /// `F(r) = (k[0] t + k[1] t^3 + k[2] t^5 + k[3] t^7) / r`.
    Fisheye([f64; 4]),
    /// Piecewise linear through `[r, F]` points with ascending `r`; constant beyond both ends.
    Spline(Vec<[f64; 2]>),
    /// `F` sampled at `0, step, 2 step, ...`, linear in between and constant beyond the end
    /// (used for models given in the source-to-destination direction, inverted once).
    Table {
        /// Radius between two samples.
        step: f64,
        /// The samples.
        values: Vec<f32>,
    },
}

/// Evaluate `c[0] + c[1] x + ...`.
fn horner(c: &[f64], x: f64) -> f64 {
    c.iter().rev().fold(0.0, |acc, &k| acc * x + k)
}

/// Piecewise linear interpolation through ascending `[x, y]` points, constant outside.
pub(crate) fn interpolate(points: &[[f64; 2]], x: f64) -> f64 {
    let i = points.partition_point(|p| p[0] < x);
    match (i.checked_sub(1).and_then(|j| points.get(j)), points.get(i)) {
        (Some(a), Some(b)) => a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]),
        (Some(a), None) => a[1],
        (None, Some(b)) => b[1],
        (None, None) => 1.0,
    }
}

impl RadialFn {
    /// `F(r)` for `r >= 0`.
    pub fn eval(&self, r: f64) -> f64 {
        match self {
            RadialFn::Identity => 1.0,
            RadialFn::Polynomial(c) => horner(c, r),
            RadialFn::Reciprocal(c) => 1.0 / horner(c, r),
            RadialFn::Fisheye(k) => {
                // The limit at the centre is k0.
                if r < 1e-9 {
                    return k[0];
                }
                let t = r.atan();
                t * horner(k, t * t) / r
            }
            RadialFn::Spline(p) => interpolate(p, r),
            RadialFn::Table { step, values } => {
                let at = (r / step).max(0.0);
                let i = (at as usize).min(values.len().saturating_sub(2));
                let f = (at - i as f64).min(1.0);
                let a = values.get(i).copied().unwrap_or(1.0) as f64;
                let b = values.get(i + 1).copied().map_or(a, f64::from);
                a + (b - a) * f
            }
        }
    }

    /// Whether `r F(r)` increases over `0..=max` (no folding, no singularity).
    pub(crate) fn is_monotonic(&self, max: f64) -> bool {
        const STEPS: usize = 512;
        let mut last = 0.0;
        (1..=STEPS).all(|i| {
            let r = max * i as f64 / STEPS as f64;
            let v = r * self.eval(r);
            let ok = v.is_finite() && v > last;
            last = v;
            ok
        })
    }
}

/// Lateral chromatic aberration of one channel relative to the reference (green) channel:
/// a green source position at normalised radius `r` is moved radially by this much.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ChromaFn {
    /// The offset from the centre is multiplied by `1 + c[0] + c[1] r + c[2] r^2 + ...`.
    Polynomial(Vec<f64>),
    /// Multiplied by `1 + d(r)`, `d` piecewise linear through `[r, d]` points.
    Spline(Vec<[f64; 2]>),
    /// Moved outwards by `s(r)` pixels, `s` piecewise linear through `[r, pixels]` points.
    Shift(Vec<[f64; 2]>),
}

impl ChromaFn {
    /// The factor on the offset from the centre at normalised radius `r` (`radius` pixels
    /// to the unit radius).
    pub fn factor(&self, r: f64, radius: f64) -> f64 {
        match self {
            ChromaFn::Polynomial(c) => 1.0 + horner(c, r),
            ChromaFn::Spline(p) => 1.0 + interpolate(p, r),
            ChromaFn::Shift(p) => {
                // Near the centre the shift is proportional to the radius.
                let r = r.max(1e-6);
                1.0 + interpolate(p, r) / (r * radius)
            }
        }
    }
}

/// The mapping of one colour channel.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ChannelWarp {
    /// Radial multiplier.
    pub radial: RadialFn,
    /// Tangential coefficients `[kt0, kt1]` (zero for the camera makers' models).
    pub tangential: [f64; 2],
    /// The radius range in which `radial` holds (its argument is clamped to it).
    pub valid_radius: Option<[f64; 2]>,
    /// Applied to the result of the radial and tangential terms.
    pub chroma: Option<ChromaFn>,
}

impl ChannelWarp {
    /// A purely radial channel.
    pub(crate) fn radial(radial: RadialFn) -> Self {
        ChannelWarp { radial, tangential: [0.0; 2], valid_radius: None, chroma: None }
    }
}

/// A geometric correction around a centre.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Warp {
    /// Optical centre, active-area pixels.
    pub center: [f64; 2],
    /// Pixels at normalised radius 1.
    pub radius: f64,
    /// Vertical distances are multiplied by this before the model (1 for square pixels).
    pub pixel_aspect: f64,
    /// Red, green and blue. Green is the geometric reference.
    pub channels: [ChannelWarp; 3],
}

impl Warp {
    /// The source position of destination position `p` for channel `c` (0 red, 1 green,
    /// 2 blue).
    pub fn source(&self, c: usize, p: [f64; 2]) -> [f64; 2] {
        let ch = &self.channels[c.min(2)];
        let dx = (p[0] - self.center[0]) / self.radius;
        let dy = (p[1] - self.center[1]) * self.pixel_aspect / self.radius;
        let r2 = dx * dx + dy * dy;
        let mut r = r2.sqrt();
        if let Some([lo, hi]) = ch.valid_radius {
            r = r.clamp(lo, hi);
        }
        let f = ch.radial.eval(r);
        let [t0, t1] = ch.tangential;
        let mut x = f * dx + t0 * 2.0 * dx * dy + t1 * (r2 + 2.0 * dx * dx);
        let mut y = f * dy + t1 * 2.0 * dx * dy + t0 * (r2 + 2.0 * dy * dy);
        if let Some(chroma) = &ch.chroma {
            let k = chroma.factor((x * x + y * y).sqrt(), self.radius);
            x *= k;
            y *= k;
        }
        [self.center[0] + x * self.radius, self.center[1] + y * self.radius / self.pixel_aspect]
    }

    /// The destination position whose green source is `s` (Newton iteration).
    pub fn destination(&self, s: [f64; 2]) -> [f64; 2] {
        let mut p = s;
        for _ in 0..40 {
            let q = self.source(1, p);
            let e = [q[0] - s[0], q[1] - s[1]];
            if e[0].abs() < 1e-5 && e[1].abs() < 1e-5 {
                break;
            }
            let h = 0.25;
            let qx = self.source(1, [p[0] + h, p[1]]);
            let qy = self.source(1, [p[0], p[1] + h]);
            let (a, b) = ((qx[0] - q[0]) / h, (qy[0] - q[0]) / h);
            let (c, d) = ((qx[1] - q[1]) / h, (qy[1] - q[1]) / h);
            let det = a * d - b * c;
            if !det.is_finite() || det.abs() < 1e-9 {
                break;
            }
            // Keep a step within the image scale so that a bad model cannot run away.
            let limit = self.radius * 0.25;
            p[0] -= ((d * e[0] - b * e[1]) / det).clamp(-limit, limit);
            p[1] -= ((a * e[1] - c * e[0]) / det).clamp(-limit, limit);
        }
        p
    }

    /// The source position for channel `c` with the geometric correction scaled by
    /// `distortion` and the aberration correction scaled by `aberration` (1 is the full
    /// calibration, 0 leaves that part uncorrected).
    pub fn source_with(&self, c: usize, p: [f64; 2], distortion: f64, aberration: f64) -> [f64; 2] {
        let full = self.source(1, p);
        let base = [p[0] + (full[0] - p[0]) * distortion, p[1] + (full[1] - p[1]) * distortion];
        if c == 1 || aberration == 0.0 {
            return base;
        }
        // The destination of the full warp that samples green at `base`.
        let q = if distortion == 1.0 { p } else { self.destination(base) };
        let green = if distortion == 1.0 { full } else { self.source(1, q) };
        let own = self.source(c, q);
        [base[0] + (own[0] - green[0]) * aberration, base[1] + (own[1] - green[1]) * aberration]
    }

    /// Whether the green channel moves any pixel.
    pub fn distorts(&self) -> bool {
        self.probes().any(|p| {
            let s = self.source(1, p);
            (s[0] - p[0]).abs() > 1e-3 || (s[1] - p[1]).abs() > 1e-3
        })
    }

    /// Whether red or blue differ from green anywhere.
    pub fn has_aberration(&self) -> bool {
        self.probes().any(|p| {
            let g = self.source(1, p);
            [0, 2].into_iter().any(|c| {
                let s = self.source(c, p);
                (s[0] - g[0]).abs() > 1e-3 || (s[1] - g[1]).abs() > 1e-3
            })
        })
    }

    /// Positions around the centre at several radii and directions.
    fn probes(&self) -> impl Iterator<Item = [f64; 2]> + '_ {
        (1..=10).flat_map(move |i| {
            let r = self.radius * i as f64 / 10.0;
            [[0.8, 0.6], [-0.6, 0.8], [1.0, 0.0], [0.0, -1.0]]
                .map(|d| [self.center[0] + d[0] * r, self.center[1] + d[1] * r])
        })
    }
}

/// A radial gain function of the normalised radius.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum GainFn {
    /// `g(r) = c[0] + c[1] r + c[2] r^2 + ...`.
    Polynomial(Vec<f64>),
    /// Piecewise linear through `[r, gain]` points.
    Spline(Vec<[f64; 2]>),
    /// The reciprocal of a relative illumination piecewise linear through `[r, fraction]`.
    Illumination(Vec<[f64; 2]>),
}

/// A vignetting (shading) correction around a centre.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RadialGain {
    /// Optical centre, active-area pixels.
    pub center: [f64; 2],
    /// Pixels at normalised radius 1.
    pub radius: f64,
    /// Vertical distances are multiplied by this.
    pub pixel_aspect: f64,
    /// The gain.
    pub gain: GainFn,
}

/// Gains outside this range mean damaged calibration.
const GAIN_RANGE: std::ops::RangeInclusive<f64> = 0.2..=16.0;

impl RadialGain {
    /// The gain at normalised radius `r`.
    pub fn at_radius(&self, r: f64) -> f64 {
        match &self.gain {
            GainFn::Polynomial(c) => horner(c, r),
            GainFn::Spline(p) => interpolate(p, r),
            GainFn::Illumination(p) => 1.0 / interpolate(p, r).max(1.0 / GAIN_RANGE.end()),
        }
    }

    /// The gain at source position `p` (active-area pixels).
    pub fn at(&self, p: [f64; 2]) -> f64 {
        let dx = p[0] - self.center[0];
        let dy = (p[1] - self.center[1]) * self.pixel_aspect;
        self.at_radius((dx * dx + dy * dy).sqrt() / self.radius)
    }

    /// Whether every gain up to normalised radius `max` is finite and plausible.
    pub(crate) fn is_plausible(&self, max: f64) -> bool {
        (0..=64).all(|i| GAIN_RANGE.contains(&self.at_radius(max * i as f64 / 64.0)))
    }
}

/// Invert a source-to-destination radial model `d = forward(s)` once into the
/// destination-to-source multiplier table, up to the destination radius `wanted` or, for a
/// model that folds over sooner, as far as it increases. `None` when it does not increase
/// up to `needed`.
pub(crate) fn invert_forward(forward: impl Fn(f64) -> f64, needed: f64, wanted: f64) -> Option<RadialFn> {
    const SAMPLES: usize = 4096;
    // Sample the source side until the destination covers the range.
    let mut hi = wanted;
    for _ in 0..8 {
        if forward(hi) >= wanted {
            break;
        }
        hi *= 1.25;
    }
    let ds = hi / SAMPLES as f64;
    let mut pairs = Vec::with_capacity(SAMPLES + 1);
    let mut last = 0.0;
    for i in 0..=SAMPLES {
        let s = ds * i as f64;
        let d = forward(s);
        if !d.is_finite() || (i > 0 && d <= last) {
            // Folding beyond the image is harmless.
            break;
        }
        last = d;
        pairs.push([d, s]);
    }
    if last < needed {
        return None;
    }
    let step = last.min(wanted) / SAMPLES as f64;
    let mut j = 1;
    let values = (0..=SAMPLES)
        .map(|i| {
            // At the centre use the slope of the first interval.
            let d = (step * i as f64).max(step * 1e-3);
            while j + 1 < pairs.len() && pairs[j][0] < d {
                j += 1;
            }
            let (a, b) = (pairs[j - 1], pairs[j]);
            let s = a[1] + (b[1] - a[1]) * (d - a[0]) / (b[0] - a[0]);
            (s / d) as f32
        })
        .collect();
    Some(RadialFn::Table { step, values })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warp(radial: RadialFn) -> Warp {
        Warp {
            center: [100.0, 60.0],
            radius: 120.0,
            pixel_aspect: 1.0,
            channels: std::array::from_fn(|_| ChannelWarp::radial(radial.clone())),
        }
    }

    #[test]
    fn identity_and_centre_are_fixed() {
        let w = warp(RadialFn::Identity);
        assert_eq!(w.source(0, [3.0, 7.0]), [3.0, 7.0]);
        assert!(!w.distorts() && !w.has_aberration());
        for radial in [
            RadialFn::Polynomial(vec![0.9, 0.0, 0.1]),
            RadialFn::Reciprocal(vec![1.0, 0.0, 0.05]),
            RadialFn::Fisheye([1.0, 0.0, 0.0, 0.0]),
        ] {
            let w = warp(radial);
            assert_eq!(w.source(1, w.center), w.center);
            assert!(w.distorts());
        }
    }

    #[test]
    fn fisheye_maps_the_angle() {
        let w = warp(RadialFn::Fisheye([1.0, 0.0, 0.0, 0.0]));
        // A destination at normalised radius 1 samples the angle atan(1).
        let s = w.source(1, [220.0, 60.0]);
        assert!((s[0] - (100.0 + 120.0 * std::f64::consts::FRAC_PI_4)).abs() < 1e-9);
    }

    #[test]
    fn destination_inverts_source() {
        // Barrel, pincushion and moustache shapes, with tangential terms.
        for c in [vec![1.0, 0.0, -0.12], vec![0.95, 0.0, 0.08], vec![1.0, 0.0, -0.2, 0.0, 0.16]] {
            let mut w = warp(RadialFn::Polynomial(c));
            w.channels[1].tangential = [0.004, -0.003];
            for p in [[10.0, 10.0], [190.0, 20.0], [100.0, 110.0], [37.0, 81.0]] {
                let back = w.destination(w.source(1, p));
                assert!((back[0] - p[0]).abs() < 1e-3 && (back[1] - p[1]).abs() < 1e-3, "{p:?} {back:?}");
            }
        }
    }

    #[test]
    fn forward_models_invert_to_the_same_curve() {
        let forward = |s: f64| s + 0.1 * s.powi(3) + 0.02 * s.powi(5);
        let f = invert_forward(forward, 1.0, 1.4).unwrap();
        for i in 1..=100 {
            let d = 1.4 * i as f64 / 100.0;
            assert!((forward(d * f.eval(d)) - d).abs() < 2e-6, "{d}");
        }
        assert!(f.is_monotonic(1.4));
        // Folding within the needed range is refused; further out the table just ends.
        assert!(invert_forward(|s| s - 0.6 * s.powi(3), 1.0, 1.4).is_none());
        let folding = invert_forward(|s| s - 0.1 * s.powi(3), 1.0, 1.4).unwrap();
        let RadialFn::Table { step, ref values } = folding else { panic!("not a table") };
        assert!((step * (values.len() - 1) as f64) < 1.3 && folding.eval(2.0) == folding.eval(1.5));
        assert!(!RadialFn::Polynomial(vec![1.0, 0.0, -0.8]).is_monotonic(1.2));
    }

    #[test]
    fn strengths_blend_each_part_alone() {
        let mut w = warp(RadialFn::Polynomial(vec![1.0, 0.0, -0.1]));
        w.channels[0].chroma = Some(ChromaFn::Polynomial(vec![0.002]));
        w.channels[2].chroma = Some(ChromaFn::Shift(vec![[0.0, 0.0], [1.0, -0.5]]));
        let p = [180.0, 20.0];
        let full = [w.source(0, p), w.source(1, p), w.source(2, p)];
        for c in 0..3 {
            let s = w.source_with(c, p, 1.0, 1.0);
            assert!((s[0] - full[c][0]).abs() < 1e-9 && (s[1] - full[c][1]).abs() < 1e-9);
            assert_eq!(w.source_with(c, p, 0.0, 0.0), p);
            // Without the aberration part every channel follows green.
            assert_eq!(w.source_with(c, p, 1.0, 0.0), full[1]);
        }
        // Aberration alone keeps the geometry (green) and still separates red and blue.
        assert_eq!(w.source_with(1, p, 0.0, 1.0), p);
        let red = w.source_with(0, p, 0.0, 1.0);
        let gap = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        assert!((gap(red, p) - gap(full[0], full[1])).abs() < 0.02);
        assert!(w.has_aberration());
    }

    #[test]
    fn gains() {
        let g = RadialGain {
            center: [0.0, 0.0],
            radius: 10.0,
            pixel_aspect: 1.0,
            gain: GainFn::Illumination(vec![[0.0, 1.0], [1.0, 0.5]]),
        };
        assert_eq!(g.at([0.0, 0.0]), 1.0);
        assert_eq!(g.at([6.0, 8.0]), 2.0);
        assert!(g.is_plausible(1.5));
        let bad = RadialGain { gain: GainFn::Polynomial(vec![1.0, 0.0, -2.0]), ..g };
        assert!(!bad.is_plausible(1.0));
    }
}
