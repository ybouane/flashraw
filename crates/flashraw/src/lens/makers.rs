//! The interpretation of each maker's embedded calibration. Every convention here was
//! checked against sample files; `docs/design/lens-correction.md` records how.

use super::CorrectionStatus;
use super::model::{ChromaFn, GainFn, RadialFn, interpolate, invert_forward};
use flashraw_core::{EmbeddedLensData, FujiLensData, NikonLensData, OlympusLensData, PanasonicLensData, SonyLensData};

/// The default crop of the frame, which the makers' radii refer to (active-area pixels).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    /// Centre of the default crop.
    pub center: [f64; 2],
    pub width: f64,
    pub height: f64,
}

impl Geometry {
    fn half_diagonal(&self) -> f64 {
        self.width.hypot(self.height) / 2.0
    }
}

/// One correction of one file.
#[derive(Debug, Clone)]
pub(crate) enum Part<T> {
    /// Interpreted and checked against samples.
    Ready(T),
    /// Interpreted, but not confirmed: applied only on request.
    Experimental(T, &'static str),
    /// Not usable, and why.
    Missing(CorrectionStatus, &'static str),
}

impl<T> Part<T> {
    fn value(&self) -> Option<&T> {
        match self {
            Part::Ready(v) | Part::Experimental(v, _) => Some(v),
            Part::Missing(..) => None,
        }
    }
}

fn absent<T>() -> Part<T> {
    Part::Missing(CorrectionStatus::NotPresent, "the file records none")
}

fn invalid<T>(why: &'static str) -> Part<T> {
    Part::Missing(CorrectionStatus::InvalidMetadata, why)
}

fn unsupported<T>(why: &'static str) -> Part<T> {
    Part::Missing(CorrectionStatus::UnsupportedLayout, why)
}

/// A maker's calibration of one file.
#[derive(Debug, Clone)]
pub(crate) struct Calibration {
    /// Optical centre, active-area pixels.
    pub center: [f64; 2],
    /// Pixels at normalised radius 1.
    pub radius: f64,
    pub distortion: Part<RadialFn>,
    /// Red and blue relative to green.
    pub aberration: Part<[ChromaFn; 2]>,
    pub vignetting: Part<GainFn>,
}

impl Calibration {
    fn none(geometry: &Geometry) -> Self {
        Calibration {
            center: geometry.center,
            radius: geometry.half_diagonal(),
            distortion: absent(),
            aberration: absent(),
            vignetting: absent(),
        }
    }
}

/// How far a model is followed (the corners of the full image are at 1; the sensor reaches
/// a little beyond the default crop).
pub(crate) const MAX_RADIUS: f64 = 1.25;

/// The normalised radius a model must cover: the corners of the default crop.
fn needed(geometry: &Geometry, radius: f64) -> f64 {
    (geometry.half_diagonal() / radius).min(MAX_RADIUS)
}

pub(crate) fn interpret(data: &EmbeddedLensData, geometry: &Geometry) -> Calibration {
    let mut c = match data {
        EmbeddedLensData::Sony(d) => sony(d, geometry),
        EmbeddedLensData::Panasonic(d) => panasonic(d, geometry),
        EmbeddedLensData::Olympus(d) => olympus(d, geometry),
        EmbeddedLensData::Fujifilm(d) => fuji(d, geometry),
        EmbeddedLensData::Nikon(d) => nikon(d, geometry),
        EmbeddedLensData::Canon(_) => canon(geometry),
        _ => Calibration::none(geometry),
    };
    // A curve that folds the image over cannot be applied.
    let radius = c.radius;
    let radius_ok = radius.is_finite() && radius >= 16.0;
    let folds = |f: &RadialFn| !(radius_ok && f.is_monotonic(needed(geometry, radius)));
    if c.distortion.value().is_some_and(folds) {
        c.distortion = invalid("the distortion curve is not increasing");
    }
    let wild = |f: &[ChromaFn; 2]| {
        let near = |f: &ChromaFn| (0..=32).all(|i| (f.factor(f64::from(i) / 32.0, radius) - 1.0).abs() < 0.05);
        !(radius_ok && f.iter().all(near))
    };
    if c.aberration.value().is_some_and(wild) {
        c.aberration = invalid("the aberration values are implausibly large");
    }
    c
}

// ------------------------------------------------------------------------------------ Sony

/// `[N, v0, ..]` with `N` knots, as the Sony tables are stored.
fn sony_table(words: &[i16], per_knot: usize) -> Option<(usize, &[i16])> {
    let count = usize::try_from(*words.first()?).ok()?;
    let n = count / per_knot;
    (count % per_knot == 0 && (2..=64).contains(&n)).then(|| words.get(1..1 + count).map(|v| (n, v)))?
}

/// Sony's knots are spread evenly from the centre (0) to the corner (1) of the full image.
fn sony_curve(values: &[i16], to: impl Fn(f64) -> f64) -> Vec<[f64; 2]> {
    let last = (values.len() - 1) as f64;
    values.iter().enumerate().map(|(i, &v)| [i as f64 / last, to(f64::from(v))]).collect()
}

fn sony(data: &SonyLensData, g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    // The radii refer to the 3:2 image even when the camera was set to another aspect.
    c.radius = g.width.max(g.height * 1.5).hypot(g.height.max(g.width / 1.5)) / 2.0;
    c.distortion = match sony_table(&data.distortion, 1) {
        Some((_, v)) if v.iter().all(|&x| x == 0) => absent(),
        Some((_, v)) => Part::Ready(RadialFn::Spline(sony_curve(v, |x| 1.0 + x / 16384.0))),
        None if data.distortion.iter().all(|&x| x == 0) => absent(),
        None => unsupported("distortion table of unknown layout"),
    };
    c.aberration = match sony_table(&data.chromatic_aberration, 2) {
        Some((_, v)) if v.iter().all(|&x| x == 0) => absent(),
        Some((n, v)) => {
            let channel = |v: &[i16]| ChromaFn::Spline(sony_curve(v, |x| x / 2_097_152.0));
            Part::Ready([channel(&v[..n]), channel(&v[n..])])
        }
        None if data.chromatic_aberration.iter().all(|&x| x == 0) => absent(),
        None => unsupported("aberration table of unknown layout"),
    };
    c.vignetting = match sony_table(&data.vignetting, 1) {
        Some((_, v)) if v.iter().all(|&x| x == 0) => absent(),
        Some((_, v)) => Part::Experimental(
            GainFn::Spline(sony_curve(v, |x| 2f64.powf(2f64.powf(x / 8192.0 - 1.0) - 0.5))),
            "the camera's JPEGs do not show this gain; the interpretation is unconfirmed",
        ),
        None if data.vignetting.iter().all(|&x| x == 0) => absent(),
        None => unsupported("shading table of unknown layout"),
    };
    c
}

// ------------------------------------------------------------------------------- Panasonic

fn panasonic(data: &PanasonicLensData, g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    let info = &data.distortion_info;
    if let Some(&[_, _, _, _, b, scale, _, flags, a, _, _, d, radius, ..]) = info.get(..13) {
        if radius > 0 {
            c.radius = f64::from(radius);
        }
        c.distortion = if flags & 15 == 0 {
            Part::Missing(CorrectionStatus::NotPresent, "the file's distortion correction is switched off")
        } else if radius <= 0 {
            invalid("no reference radius")
        } else if [a, b, d, scale] == [0; 4] {
            absent()
        } else {
            // Stored from source to destination: d = s (r + a r^3 + b r^5 + c r^7).
            let [a, b, d] = [a, b, d].map(|v| f64::from(v) / 32768.0);
            let s = 1.0 / (1.0 + f64::from(scale) / 32768.0);
            let forward = move |r: f64| {
                let r2 = r * r;
                s * r * (1.0 + r2 * (a + r2 * (b + r2 * d)))
            };
            match invert_forward(forward, needed(g, c.radius), MAX_RADIUS) {
                Some(f) => Part::Ready(f),
                None => invalid("the distortion polynomial cannot be inverted over the image"),
            }
        };
    } else if !info.is_empty() {
        c.distortion = unsupported("distortion block of unknown length");
    }
    // The aberration table: four radii in pixels and four red and blue shifts there, in
    // thousandths of a pixel.
    let words = &data.aberration_info;
    if words.len() >= 30 {
        let pick = |at: [usize; 4]| at.map(|i| f64::from(words[i]));
        let radii = pick([17, 16, 4, 11]);
        let red = pick([12, 23, 8, 26]);
        let blue = pick([27, 10, 20, 29]);
        c.aberration = if red.iter().chain(&blue).all(|&v| v == 0.0) {
            absent()
        } else if radii[0] <= 0.0 || radii.windows(2).any(|w| w[1] <= w[0]) {
            unsupported("aberration block of unknown layout")
        } else {
            let channel = |v: [f64; 4]| {
                let mut points = vec![[0.0, 0.0]];
                points.extend(radii.iter().zip(v).map(|(&r, v)| [r / c.radius, -v / 1000.0]));
                ChromaFn::Shift(points)
            };
            Part::Ready([channel(red), channel(blue)])
        };
    }
    c
}

// --------------------------------------------------------------------------------- Olympus

fn olympus(data: &OlympusLensData, g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    // The radii refer to the camera's full image, whatever aspect was chosen.
    if let Some((w, h)) = data.image_size {
        let half = f64::from(w).hypot(f64::from(h)) / 2.0;
        if half >= g.half_diagonal() * 0.9 {
            c.radius = half;
        }
    }
    c.distortion = match data.distortion[..] {
        [] => absent(),
        [k2, k4, k6, scale] => {
            let [k2, k4, k6, s] = [k2, k4, k6, scale].map(f64::from);
            if [k2, k4, k6] == [0.0; 3] && s == 1.0 {
                absent()
            } else if ![k2, k4, k6, s].iter().all(|v| v.is_finite()) || !(0.5..=1.5).contains(&s) {
                invalid("distortion coefficients out of range")
            } else {
                // t = r s; source = t (1 + k2 t^2 + k4 t^4 + k6 t^6).
                Part::Ready(RadialFn::Polynomial(vec![
                    s,
                    0.0,
                    k2 * s.powi(3),
                    0.0,
                    k4 * s.powi(5),
                    0.0,
                    k6 * s.powi(7),
                ]))
            }
        }
        _ => unsupported("distortion record of unknown length"),
    };
    c.aberration = match data.chromatic_aberration[..] {
        [] => absent(),
        [r0, r2, r4, b0, b2, b4] => {
            let all = [r0, r2, r4, b0, b2, b4];
            if all.iter().all(|&v| v == 0.0) {
                absent()
            } else if !all.iter().all(|v| v.is_finite()) {
                invalid("aberration coefficients are not finite")
            } else {
                let channel = |k: [f32; 3]| ChromaFn::Polynomial(vec![k[0].into(), 0.0, k[1].into(), 0.0, k[2].into()]);
                Part::Ready([channel([r0, r2, r4]), channel([b0, b2, b4])])
            }
        }
        _ => unsupported("aberration record of unknown length"),
    };
    c
}

// -------------------------------------------------------------------------------- Fujifilm

fn ratios(v: &[(i32, i32)]) -> Option<Vec<f64>> {
    v.iter()
        .map(|&(n, d)| match (n, d) {
            (_, 0) => (n == 0).then_some(0.0),
            _ => Some(f64::from(n) / f64::from(d)),
        })
        .collect()
}

/// `[header, r1 .. rn, v1 .. vn]` as `(radii, values)` with ascending radii.
fn fuji_table(v: &[f64]) -> Option<(&[f64], &[f64])> {
    let n = v.len().checked_sub(1)? / 2;
    if n < 2 || v.len() != 2 * n + 1 {
        return None;
    }
    let (radii, values) = v[1..].split_at(n);
    (radii[0] >= 0.0 && radii[n - 1] <= 2.0 && radii.windows(2).all(|w| w[1] > w[0])).then_some((radii, values))
}

/// The knots of a Fujifilm table, with the centre added when the table starts elsewhere.
fn fuji_points(radii: &[f64], values: &[f64], centre: f64, to: impl Fn(f64) -> f64) -> Vec<[f64; 2]> {
    let mut points = Vec::with_capacity(radii.len() + 1);
    if radii[0] > 0.0 {
        points.push([0.0, to(centre)]);
    }
    points.extend(radii.iter().zip(values).map(|(&r, &v)| [r, to(v)]));
    points
}

fn fuji(data: &FujiLensData, g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    // The crop modes record the middle of the sensor, whose radii are 1.25 times smaller
    // than the calibration's.
    if matches!(data.crop_mode, Some(2 | 4)) {
        c.radius *= 1.25;
    }
    let distortion = ratios(&data.distortion);
    let table = distortion.as_deref().and_then(fuji_table);
    c.distortion = match (data.distortion.is_empty(), table) {
        (true, _) => absent(),
        (_, None) => unsupported("distortion table of unknown layout"),
        (_, Some((_, v))) if v.iter().all(|&x| x == 0.0) => absent(),
        (_, Some((radii, values))) if values.iter().all(|&v| v > -50.0 && v < 100.0) => {
            // Percentages by source radius: destination = source / (1 + d(source) / 100).
            let d = fuji_points(radii, values, 0.0, |v| 1.0 + v / 100.0);
            match invert_forward(|s| s / interpolate(&d, s), needed(g, c.radius), MAX_RADIUS) {
                Some(f) => Part::Ready(f),
                None => invalid("the distortion table cannot be inverted over the image"),
            }
        }
        _ => invalid("distortion values out of range"),
    };
    if let (Some(v), Some((radii, _))) = (ratios(&data.chromatic_aberration), table) {
        let n = radii.len();
        // Nine knots: red from word 10, blue from word 19. Eleven: the first knot is zero.
        let split = match (n, v.len()) {
            (9, 29) => Some((v[10..19].to_vec(), v[19..28].to_vec())),
            (11, 31) => Some(([&[0.0], &v[11..21]].concat(), [&[0.0], &v[21..31]].concat())),
            _ => None,
        };
        c.aberration = match split {
            _ if v.is_empty() => absent(),
            None => unsupported("aberration table of unknown layout"),
            Some((r, b)) if r.iter().chain(&b).all(|&x| x == 0.0) => absent(),
            Some((r, b)) => {
                let channel = |v: &[f64]| ChromaFn::Spline(fuji_points(radii, v, 0.0, |x| x));
                Part::Ready([channel(&r), channel(&b)])
            }
        };
    } else if !data.chromatic_aberration.is_empty() {
        c.aberration = unsupported("aberration table without a readable distortion table");
    }
    let vignetting = ratios(&data.vignetting);
    c.vignetting = match (data.vignetting.is_empty(), vignetting.as_deref().and_then(fuji_table)) {
        (true, _) => absent(),
        (_, None) => unsupported("shading table of unknown layout"),
        (_, Some((_, v))) if v.iter().all(|&x| x == 100.0) => absent(),
        // Relative illumination in percent.
        (_, Some((radii, v))) if v.iter().all(|&x| x > 5.0 && x <= 200.0) => {
            Part::Ready(GainFn::Illumination(fuji_points(radii, v, 100.0, |x| x / 100.0)))
        }
        _ => invalid("illumination values out of range"),
    };
    c
}

// ----------------------------------------------------------------------------------- Nikon

/// Signed rationals at byte offsets of one `NikonNEFInfo` block.
struct Block<'a> {
    bytes: &'a [u8],
    big_endian: bool,
}

impl Block<'_> {
    fn word(&self, at: usize) -> Option<i32> {
        let b: [u8; 4] = self.bytes.get(at..at + 4)?.try_into().ok()?;
        Some(if self.big_endian { i32::from_be_bytes(b) } else { i32::from_le_bytes(b) })
    }
    fn rational(&self, at: usize) -> Option<f64> {
        let (n, d) = (self.word(at)?, self.word(at + 4)?);
        match d {
            0 => (n == 0).then_some(0.0),
            _ => Some(f64::from(n) / f64::from(d as u32)),
        }
    }
    fn rationals<const N: usize>(&self, at: [usize; N]) -> Option<[f64; N]> {
        let mut out = [0.0; N];
        for (o, at) in out.iter_mut().zip(at) {
            *o = self.rational(at)?;
        }
        Some(out)
    }
}

fn nikon(data: &NikonLensData, g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    let block = |bytes| Block { bytes, big_endian: data.big_endian };
    // The optical centre moves with the sensor stabiliser: its displacement in pixels.
    let shift = block(&data.center).rationals([4, 12]);
    if let Some([x, y]) = shift.filter(|[x, y]| x.abs() < g.width * 0.05 && y.abs() < g.height * 0.05) {
        c.center = [g.center[0] + x, g.center[1] + y];
    }
    let d = &data.distortion;
    c.distortion = if d.is_empty() {
        absent()
    } else if !d.starts_with(b"0100") {
        unsupported("DistortionInfo of an unknown version")
    } else if d.get(4) == Some(&0) {
        Part::Missing(CorrectionStatus::NotPresent, "the file's distortion correction is switched off")
    } else {
        match block(d).rationals([20, 28, 36, 64]) {
            None => invalid("DistortionInfo is too short"),
            Some([k1, k2, k3, q]) if [k1, k2, k3, q] == [0.0; 4] => absent(),
            Some([_, _, _, q]) if q.abs() >= 0.5 => invalid("distortion scale out of range"),
            // (1 + k3 r^2 + k2 r^3 + k1 r^4) / (1 + q).
            Some([k1, k2, k3, q]) => {
                let s = 1.0 / (1.0 + q);
                Part::Ready(RadialFn::Polynomial(vec![s, 0.0, k3 * s, k2 * s, k1 * s]))
            }
        }
    };
    let a = &data.chromatic_aberration;
    c.aberration = if a.is_empty() {
        absent()
    } else if !a.starts_with(b"0100") {
        unsupported("aberration block of an unknown version")
    } else {
        let b = block(a);
        // Per channel: terms in r^3, r^2 and r, then the constant.
        match (b.word(16), b.word(52), b.rationals([20, 28, 36, 44]), b.rationals([56, 64, 72, 80])) {
            (Some(3), Some(3), Some(red), Some(blue)) => {
                if red.iter().chain(&blue).all(|&v| v == 0.0) {
                    absent()
                } else {
                    let channel = |[r3, r2, r1, k]: [f64; 4]| ChromaFn::Polynomial(vec![k, r1, r2, r3]);
                    Part::Ready([channel(red), channel(blue)])
                }
            }
            _ => unsupported("aberration block of unknown layout"),
        }
    };
    let v = &data.vignetting;
    c.vignetting = if v.is_empty() {
        absent()
    } else if !v.starts_with(b"0100") {
        unsupported("VignettingInfo of an unknown version")
    } else {
        match (block(v).word(16), block(v).rationals([20, 36, 52, 68])) {
            (Some(8), Some(k)) if k == [0.0; 4] => absent(),
            (Some(8), Some([a, b, c, d])) => Part::Experimental(
                GainFn::Polynomial(vec![1.0, 0.0, d, 0.0, c, 0.0, b, 0.0, a]),
                "the camera's JPEGs show only part of this gain (40 to 80 %); its scale is unconfirmed",
            ),
            _ => unsupported("VignettingInfo of unknown layout"),
        }
    };
    c
}

// ----------------------------------------------------------------------------------- Canon

/// Canon records curves whose meaning is not established: nothing is applied.
fn canon(g: &Geometry) -> Calibration {
    let mut c = Calibration::none(g);
    c.distortion = unsupported("no distortion model has been identified in Canon files");
    c.aberration = unsupported("the correction record's colour curves are not understood");
    c.vignetting = unsupported("a falloff curve is recorded, but its radius unit and strength are unconfirmed");
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry { center: [2999.5, 1999.5], width: 6000.0, height: 4000.0 };

    fn ready<T>(p: &Part<T>) -> &T {
        match p {
            Part::Ready(v) => v,
            Part::Experimental(..) => panic!("experimental"),
            Part::Missing(s, why) => panic!("{s:?}: {why}"),
        }
    }

    fn status<T>(p: &Part<T>) -> Option<CorrectionStatus> {
        match p {
            Part::Missing(s, _) => Some(*s),
            _ => None,
        }
    }

    #[test]
    fn sony_tables() {
        let mut d = SonyLensData::default();
        d.distortion = vec![3, 0, -164, -656];
        d.chromatic_aberration = vec![4, 1024, 2048, -1024, 0];
        d.vignetting = vec![2, 0, 8192];
        let c = sony(&d, &G);
        let f = ready(&c.distortion);
        assert_eq!(f.eval(0.0), 1.0);
        assert!((f.eval(0.5) - (1.0 - 164.0 / 16384.0)).abs() < 1e-12);
        assert!((f.eval(1.0) - (1.0 - 656.0 / 16384.0)).abs() < 1e-12);
        let [red, blue] = ready(&c.aberration);
        assert!((red.factor(1.0, c.radius) - (1.0 + 2048.0 / 2_097_152.0)).abs() < 1e-12);
        assert!((blue.factor(0.0, c.radius) - (1.0 - 1024.0 / 2_097_152.0)).abs() < 1e-12);
        let Part::Experimental(GainFn::Spline(g), _) = &c.vignetting else { panic!("vignetting") };
        assert_eq!(g[0], [0.0, 1.0]);
        // A 16:9 crop keeps the radius of the 3:2 image.
        let wide = Geometry { height: 3376.0, ..G };
        assert!((sony(&d, &wide).radius - c.radius).abs() < 1e-9);
        // Zero tables mean nothing to correct; a wrong count is not guessed at.
        d.distortion = vec![0, 0, 0];
        d.chromatic_aberration = vec![40, 1];
        let c = sony(&d, &G);
        assert_eq!(status(&c.distortion), Some(CorrectionStatus::NotPresent));
        assert_eq!(status(&c.aberration), Some(CorrectionStatus::UnsupportedLayout));
    }

    #[test]
    fn panasonic_blocks() {
        let mut d = PanasonicLensData::default();
        d.distortion_info = vec![0, 0, 0, 0, 222, -246, 0, 1, 3561, 0, 0, -738, 3606, 0, 0, 0];
        let mut words = vec![0i16; 32];
        for (i, v) in [(17, 1000), (16, 2000), (4, 2500), (11, 3000), (12, -500), (29, 800)] {
            words[i] = v;
        }
        d.aberration_info = words;
        let c = panasonic(&d, &G);
        assert_eq!(c.radius, 3606.0);
        // The table inverts d = s (r + a r^3 + b r^5 + c r^7).
        let f = ready(&c.distortion);
        let s = 1.0 / (1.0 - 246.0 / 32768.0);
        let [a, b, k] = [3561.0, 222.0, -738.0].map(|v: f64| v / 32768.0);
        for i in 1..=10 {
            let r = i as f64 / 10.0;
            let x = r * f.eval(r);
            assert!((s * (x + a * x.powi(3) + b * x.powi(5) + k * x.powi(7)) - r).abs() < 3e-6);
        }
        let [red, blue] = ready(&c.aberration);
        // -500 thousandths: half a pixel outwards at 1000 px.
        let at = |f: &ChromaFn, px: f64| (f.factor(px / c.radius, c.radius) - 1.0) * px;
        assert!((at(red, 1000.0) - 0.5).abs() < 1e-9 && (at(red, 500.0) - 0.25).abs() < 1e-9);
        assert!((at(blue, 3000.0) + 0.8).abs() < 1e-9);
        // The distortion flag does not govern the aberration table.
        d.distortion_info[7] = 0;
        let c = panasonic(&d, &G);
        assert_eq!(status(&c.distortion), Some(CorrectionStatus::NotPresent));
        ready(&c.aberration);
        d.aberration_info[16] = 10;
        assert_eq!(status(&panasonic(&d, &G).aberration), Some(CorrectionStatus::UnsupportedLayout));
    }

    #[test]
    fn olympus_records() {
        let mut d = OlympusLensData::default();
        d.distortion = vec![-0.1, 0.02, 0.0, 1.05];
        d.chromatic_aberration = vec![0.001, 0.0, 0.0, -0.001, 0.0, 0.0];
        d.image_size = Some((6000, 4500));
        let c = olympus(&d, &G);
        assert_eq!(c.radius, 3750.0);
        let r = 0.8;
        let t = r * f64::from(1.05f32);
        let want = t * (1.0 + f64::from(-0.1f32) * t * t + f64::from(0.02f32) * t.powi(4));
        assert!((r * ready(&c.distortion).eval(r) - want).abs() < 1e-12);
        ready(&c.aberration);
        d.distortion = vec![0.0, 0.0, 0.0, 1.0];
        assert_eq!(status(&olympus(&d, &G).distortion), Some(CorrectionStatus::NotPresent));
        d.distortion = vec![f32::NAN, 0.0, 0.0, 1.0];
        assert_eq!(status(&olympus(&d, &G).distortion), Some(CorrectionStatus::InvalidMetadata));
    }

    #[test]
    fn fuji_tables_of_both_layouts() {
        for n in [9usize, 11] {
            let radii: Vec<(i32, i32)> = (1..=n as i32).map(|i| (i * 100, n as i32 * 100)).collect();
            let table = |v: Vec<i32>| [vec![(3749, 9)], radii.clone(), v.iter().map(|&x| (x, 100)).collect()].concat();
            let mut d = FujiLensData::default();
            d.distortion = table((1..=n as i32).map(|i| -i * 40).collect());
            d.vignetting = table((1..=n as i32).map(|i| 10000 - i * 300).collect());
            d.chromatic_aberration = vec![(0, 1); if n == 9 { 29 } else { 31 }];
            d.chromatic_aberration[if n == 9 { 18 } else { 20 }] = (1, 1000);
            let c = fuji(&d, &G);
            // Destination = source / D(source).
            let f = ready(&c.distortion);
            let source = 0.7 * f.eval(0.7);
            let d_at = 1.0
                + interpolate(&(0..=n).map(|i| [i as f64 / n as f64, -(i as f64) * 0.4]).collect::<Vec<_>>(), source)
                    / 100.0;
            assert!((source / d_at - 0.7).abs() < 1e-5, "{n}: {source}");
            let [red, blue] = ready(&c.aberration);
            assert!((red.factor(1.0, c.radius) - 1.001).abs() < 1e-12, "{n}");
            assert_eq!(blue.factor(1.0, c.radius), 1.0);
            let Part::Ready(g @ GainFn::Illumination(_)) = &c.vignetting else { panic!("vignetting") };
            let GainFn::Illumination(p) = g else { unreachable!() };
            assert_eq!(p[0], [0.0, 1.0]);
            assert!((p[n][1] - (100.0 - 3.0 * n as f64) / 100.0).abs() < 1e-12);
            // Crop modes 2 and 4 widen the radius.
            d.crop_mode = Some(2);
            assert_eq!(fuji(&d, &G).radius, c.radius * 1.25);
        }
        let mut d = FujiLensData::default();
        d.distortion = vec![(1, 1); 8];
        d.vignetting = vec![(1, 0); 19];
        let c = fuji(&d, &G);
        assert_eq!(status(&c.distortion), Some(CorrectionStatus::UnsupportedLayout));
        assert_eq!(status(&c.vignetting), Some(CorrectionStatus::UnsupportedLayout));
    }

    fn rationals(len: usize, at: &[(usize, i32)]) -> Vec<u8> {
        let mut b = vec![0u8; len];
        b[..4].copy_from_slice(b"0100");
        for &(i, v) in at {
            b[i..i + 4].copy_from_slice(&v.to_le_bytes());
            b[i + 4..i + 8].copy_from_slice(&(1i32 << 20).to_le_bytes());
        }
        b
    }

    #[test]
    fn nikon_blocks() {
        let unit = 1 << 20;
        let mut d = NikonLensData::default();
        d.distortion = rationals(84, &[(20, unit / 100), (28, -unit / 50), (36, unit / 20), (64, unit / 16)]);
        d.distortion[4] = 3;
        d.center = rationals(24, &[(4, -3 * unit), (12, 5 * unit)]);
        let mut a = rationals(104, &[(20, 100), (28, 200), (44, 300), (56, 10), (80, -20)]);
        a[16..20].copy_from_slice(&3i32.to_le_bytes());
        a[52..56].copy_from_slice(&3i32.to_le_bytes());
        d.chromatic_aberration = a;
        let c = nikon(&d, &G);
        assert_eq!(c.center, [G.center[0] - 3.0, G.center[1] + 5.0]);
        let x: f64 = 0.6;
        let k = |v: i32| f64::from(v) / f64::from(unit);
        let want =
            (1.0 + k(unit / 20) * x * x + k(-unit / 50) * x.powi(3) + k(unit / 100) * x.powi(4)) / (1.0 + k(unit / 16));
        assert!((ready(&c.distortion).eval(x) - want).abs() < 1e-12);
        let [red, blue] = ready(&c.aberration);
        let want = 1.0 + k(300) + k(200) * x * x + k(100) * x.powi(3);
        assert!((red.factor(x, c.radius) - want).abs() < 1e-12);
        assert!((blue.factor(x, c.radius) - (1.0 + k(-20) + k(10) * x.powi(3))).abs() < 1e-12);
        d.distortion[4] = 0;
        assert_eq!(status(&nikon(&d, &G).distortion), Some(CorrectionStatus::NotPresent));
        d.distortion.truncate(30);
        d.distortion[4] = 3;
        assert_eq!(status(&nikon(&d, &G).distortion), Some(CorrectionStatus::InvalidMetadata));
    }

    #[test]
    fn damaged_blocks_never_panic() {
        for len in 0..120 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let mut n = NikonLensData::default();
            let mut block = b"0100".to_vec();
            block.extend(&bytes);
            (n.distortion, n.vignetting) = (block.clone(), block.clone());
            (n.chromatic_aberration, n.center) = (block, bytes.clone());
            interpret(&EmbeddedLensData::Nikon(n), &G);
            // Words of both signs.
            let words: Vec<i16> = bytes.iter().map(|&b| (u16::from(b) * 257) as i16).collect();
            let mut p = PanasonicLensData::default();
            (p.distortion_info, p.aberration_info) = (words.clone(), words.clone());
            interpret(&EmbeddedLensData::Panasonic(p), &G);
            let mut s = SonyLensData::default();
            (s.distortion, s.chromatic_aberration, s.vignetting) = (words.clone(), words.clone(), words.clone());
            interpret(&EmbeddedLensData::Sony(s), &G);
            let mut o = OlympusLensData::default();
            o.distortion = words.iter().take(4).map(|&w| f32::from(w)).collect();
            o.chromatic_aberration = words.iter().take(6).map(|&w| f32::from(w)).collect();
            interpret(&EmbeddedLensData::Olympus(o), &G);
            let mut f = FujiLensData::default();
            f.distortion = words.iter().map(|&w| (i32::from(w), i32::from(w % 3))).collect();
            (f.chromatic_aberration, f.vignetting) = (f.distortion.clone(), f.distortion.clone());
            interpret(&EmbeddedLensData::Fujifilm(f), &G);
        }
    }
}
