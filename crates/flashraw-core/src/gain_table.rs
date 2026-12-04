//! DNG gain table maps (`ProfileGainTableMap`, DNG 1.6, and `ProfileGainTableMap2`,
//! DNG 1.7): a coarse grid of tables that give a gain for a pixel from its position and
//! brightness. Cameras write them to carry their local tone mapping (shadows lifted,
//! highlights held) with the raw data. This module holds and parses the data; the `flashraw`
//! crate applies it.
//!
//! Implemented from the public DNG specification, 1.6.0.0 and 1.7.1.0 (the tag descriptions
//! and "Details on sampling conventions").

use crate::{Error, Result};
use std::sync::Arc;

/// Most gains accepted (tables x table points).
const MAX_GAINS: usize = 1 << 24;
/// Bytes of the fields before the gains: version 1.
const HEADER_V1: usize = 64;
/// Bytes of the fields before the gains: version 2.
const HEADER_V2: usize = 80;

/// A parsed gain table map.
///
/// The gain of a pixel is read from the tables around its position, interpolated
/// bilinearly between them and linearly between the entries of each table, at the index
/// [`GainTableMap::table_input`] gives.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct GainTableMap {
    /// Tables vertically and horizontally (`MapPointsV`, `MapPointsH`).
    pub points_v: u32,
    pub points_h: u32,
    /// Distance between tables as a fraction of the image height and width.
    pub spacing_v: f64,
    pub spacing_h: f64,
    /// Position of the first table as a fraction of the image height and width (may be
    /// negative or beyond 1).
    pub origin_v: f64,
    pub origin_h: f64,
    /// Entries of each table (`MapPointsN`).
    pub points_n: u32,
    /// `MapInputWeights`: weights of `R, G, B, min(R,G,B), max(R,G,B)`.
    pub input_weights: [f32; 5],
    /// Exponent applied to the weighted input (`Gamma` of version 2; 1 for version 1).
    pub gamma: f32,
    /// `points_v * points_h * points_n` gains: tables row by row, each table's entries in
    /// order. Integer gains of version 2 are already mapped to `GainMin ..= GainMax`.
    pub gains: Arc<[f32]>,
    /// 1 (`ProfileGainTableMap`) or 2 (`ProfileGainTableMap2`).
    pub version: u8,
}

/// Reads numbers in one byte order.
struct Fields<'a> {
    data: &'a [u8],
    big: bool,
    at: usize,
}

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let b = self.data.get(self.at..self.at + N).ok_or_else(|| bad("data ends inside the header"))?;
        self.at += N;
        Ok(b.try_into().expect("length checked"))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take()?;
        Ok(if self.big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> Result<f64> {
        let b = self.take()?;
        Ok(if self.big { f64::from_be_bytes(b) } else { f64::from_le_bytes(b) })
    }
}

fn bad(why: &str) -> Error {
    Error::invalid_metadata(format!("gain table map: {why}"))
}

/// IEEE 754 binary16 to `f32`.
fn half(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 31) as u32, (h & 1023) as u32);
    let v = match exp {
        0 => man as f32 * (-24f32).exp2(),
        31 => {
            if man == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => f32::from_bits(((exp + 112) << 23) | (man << 13)),
    };
    if sign == 1 { -v } else { v }
}

impl GainTableMap {
    /// Parse the value of the `ProfileGainTableMap` (`version` 1) or `ProfileGainTableMap2`
    /// (`version` 2) tag, whose numbers are in the byte order of the file (`big_endian`).
    /// Bytes after the last gain are ignored (some cameras pad the tag).
    ///
    /// # Errors
    /// [`Error::InvalidMetadata`] for sizes that do not fit the data or the limits, and for
    /// values the specification does not allow (non-finite or negative gains, a gamma outside
    /// 0.25 to 4, an unknown data type).
    pub fn parse(data: &[u8], big_endian: bool, version: u8) -> Result<Self> {
        if !matches!(version, 1 | 2) {
            return Err(Error::InvalidArgument(format!("gain table map version {version}")));
        }
        let mut f = Fields { data, big: big_endian, at: 0 };
        let (points_v, points_h) = (f.u32()?, f.u32()?);
        let (spacing_v, spacing_h) = (f.f64()?, f.f64()?);
        let (origin_v, origin_h) = (f.f64()?, f.f64()?);
        let points_n = f.u32()?;
        let mut input_weights = [0f32; 5];
        for w in &mut input_weights {
            *w = f.f32()?;
        }
        let (data_type, gamma, min, max) =
            if version == 2 { (f.u32()?, f.f32()?, f.f32()?, f.f32()?) } else { (3, 1.0, 0.0, 1.0) };
        debug_assert_eq!(f.at, if version == 2 { HEADER_V2 } else { HEADER_V1 });

        let count = [points_v, points_h, points_n]
            .iter()
            .try_fold(1usize, |a, &d| a.checked_mul(d as usize))
            .filter(|n| (1..=MAX_GAINS).contains(n))
            .ok_or_else(|| bad("no tables, or too many"))?;
        let spacing_ok = |s: f64, n: u32| s.is_finite() && (n == 1 || s > 0.0);
        if !spacing_ok(spacing_v, points_v) || !spacing_ok(spacing_h, points_h) {
            return Err(bad("table spacing is not positive"));
        }
        if !origin_v.is_finite() || !origin_h.is_finite() || input_weights.iter().any(|w| !w.is_finite()) {
            return Err(bad("non-finite origin or input weights"));
        }
        if !(0.25..=4.0).contains(&gamma) {
            return Err(bad("gamma outside 0.25 to 4"));
        }
        let width = match data_type {
            0 => 1,
            1 | 2 => 2,
            3 => 4,
            _ => return Err(bad("unknown data type")),
        };
        let bytes = data.get(f.at..f.at + count * width).ok_or_else(|| bad("data ends inside the tables"))?;
        if data_type < 2 && !(min.is_finite() && max.is_finite()) {
            return Err(bad("non-finite GainMin or GainMax"));
        }
        let u16_at = |c: &[u8]| {
            let b = [c[0], c[1]];
            if big_endian { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }
        };
        // Integer gains map linearly onto [min, max]; doing it here is the same as mapping the
        // interpolated integer value.
        let gains: Arc<[f32]> = match data_type {
            0 => bytes.iter().map(|&v| min + v as f32 / 255.0 * (max - min)).collect(),
            1 => bytes.chunks_exact(2).map(|c| min + u16_at(c) as f32 / 65535.0 * (max - min)).collect(),
            2 => bytes.chunks_exact(2).map(|c| half(u16_at(c))).collect(),
            _ => bytes
                .chunks_exact(4)
                .map(|c| {
                    let b = [c[0], c[1], c[2], c[3]];
                    if big_endian { f32::from_be_bytes(b) } else { f32::from_le_bytes(b) }
                })
                .collect(),
        };
        if gains.iter().any(|g| !g.is_finite() || *g < 0.0) {
            return Err(bad("a gain is negative or not finite"));
        }
        Ok(GainTableMap {
            points_v,
            points_h,
            spacing_v,
            spacing_h,
            origin_v,
            origin_h,
            points_n,
            input_weights,
            gamma,
            gains,
            version,
        })
    }

    /// The value of a little-endian `ProfileGainTableMap2` tag holding this map with 32-bit
    /// float gains.
    pub fn to_tag_v2(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_V2 + 4 * self.gains.len());
        out.extend(self.points_v.to_le_bytes());
        out.extend(self.points_h.to_le_bytes());
        for v in [self.spacing_v, self.spacing_h, self.origin_v, self.origin_h] {
            out.extend(v.to_le_bytes());
        }
        out.extend(self.points_n.to_le_bytes());
        for w in self.input_weights {
            out.extend(w.to_le_bytes());
        }
        out.extend(3u32.to_le_bytes());
        for v in [self.gamma, 0.0, 1.0] {
            out.extend(v.to_le_bytes());
        }
        out.extend(self.gains.iter().flat_map(|g| g.to_le_bytes()));
        out
    }

    /// The table input of a pixel: the weighted sum of its linear ProPhoto (RIMM) channels,
    /// smallest and largest, after the baseline exposure, clamped to `0 ..= 1` and raised to
    /// the gamma.
    #[inline]
    pub fn table_input(&self, rgb: [f32; 3]) -> f32 {
        let [r, g, b] = rgb;
        let w = &self.input_weights;
        let s = w[0] * r + w[1] * g + w[2] * b + w[3] * r.min(g).min(b) + w[4] * r.max(g).max(b);
        // NaN becomes 0.
        let s = if s > 0.0 { s.min(1.0) } else { 0.0 };
        if self.gamma == 1.0 { s } else { s.powf(self.gamma) }
    }

    /// The two tables around position `p` (a fraction of the image) along one axis, and the
    /// weight of the second.
    #[inline]
    pub fn cell(p: f64, origin: f64, spacing: f64, points: u32) -> (u32, u32, f32) {
        if points <= 1 {
            return (0, 0, 0.0);
        }
        let t = ((p - origin) / spacing).clamp(0.0, (points - 1) as f64);
        let i = (t as u32).min(points - 2);
        (i, i + 1, (t - i as f64) as f32)
    }

    /// The gain of a table (`row`, `col`) at table input `input`.
    #[inline]
    fn entry(&self, row: u32, col: u32, input: f32) -> f32 {
        let n = self.points_n as usize;
        let at = (input * self.points_n as f32).clamp(0.0, (n - 1) as f32);
        let i = at as usize;
        let r = at - i as f32;
        let base = (row as usize * self.points_h as usize + col as usize) * n;
        let t = &self.gains[base..base + n];
        let a = t[i];
        if r > 0.0 { a + (t[i + 1] - a) * r } else { a }
    }

    /// The gain at the cells `v` and `h` (from [`GainTableMap::cell`]) for table input `input`.
    #[inline]
    pub fn gain_in(&self, v: (u32, u32, f32), h: (u32, u32, f32), input: f32) -> f32 {
        let top = {
            let a = self.entry(v.0, h.0, input);
            a + (self.entry(v.0, h.1, input) - a) * h.2
        };
        if v.2 == 0.0 {
            return top;
        }
        let a = self.entry(v.1, h.0, input);
        let bottom = a + (self.entry(v.1, h.1, input) - a) * h.2;
        top + (bottom - top) * v.2
    }

    /// The gain for the pixel at (`u`, `v`), fractions of the image width and height measured
    /// from pixel centres, whose table input is `input`.
    pub fn gain_at(&self, u: f64, v: f64, input: f32) -> f32 {
        self.gain_in(
            Self::cell(v, self.origin_v, self.spacing_v, self.points_v),
            Self::cell(u, self.origin_h, self.spacing_h, self.points_h),
            input,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version 1 or 2 tag with `v` x `h` tables of `n` entries.
    #[allow(clippy::too_many_arguments)]
    fn tag(big: bool, version: u8, v: u32, h: u32, n: u32, data_type: u32, gamma: f32, gains: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let u32b = |x: u32| if big { x.to_be_bytes() } else { x.to_le_bytes() };
        let f64b = |x: f64| if big { x.to_be_bytes() } else { x.to_le_bytes() };
        out.extend(u32b(v));
        out.extend(u32b(h));
        for x in [0.5, 0.25, 0.25, 0.125] {
            out.extend(f64b(x));
        }
        out.extend(u32b(n));
        for w in [0.5f32, 0.5, 0.0, 0.0, 0.0] {
            out.extend(u32b(w.to_bits()));
        }
        if version == 2 {
            out.extend(u32b(data_type));
            for x in [gamma, 1.0, 3.0] {
                out.extend(u32b(x.to_bits()));
            }
        }
        out.extend_from_slice(gains);
        out
    }

    fn floats(big: bool, v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| if big { x.to_be_bytes() } else { x.to_le_bytes() }).collect()
    }

    #[test]
    fn parses_both_byte_orders() {
        for big in [false, true] {
            let gains: Vec<f32> = (0..2 * 3 * 4).map(|i| i as f32 / 8.0).collect();
            let m = GainTableMap::parse(&tag(big, 1, 2, 3, 4, 3, 1.0, &floats(big, &gains)), big, 1).unwrap();
            assert_eq!((m.points_v, m.points_h, m.points_n, m.version), (2, 3, 4, 1));
            assert_eq!((m.spacing_v, m.spacing_h, m.origin_v, m.origin_h), (0.5, 0.25, 0.25, 0.125));
            assert_eq!((&m.gains[..], m.gamma), (&gains[..], 1.0));
            // Trailing bytes (padded tags) are ignored.
            let mut padded = tag(big, 1, 2, 3, 4, 3, 1.0, &floats(big, &gains));
            padded.extend([0xAB; 100]);
            assert_eq!(GainTableMap::parse(&padded, big, 1).unwrap(), m);
        }
    }

    #[test]
    fn version_2_data_types_map_to_gains() {
        let m = GainTableMap::parse(&tag(false, 2, 1, 1, 3, 0, 2.0, &[0, 51, 255]), false, 2).unwrap();
        assert_eq!((&m.gains[..], m.gamma), (&[1.0f32, 1.4, 3.0][..], 2.0));
        let u16s: Vec<u8> = [0u16, 65535].iter().flat_map(|v| v.to_be_bytes()).collect();
        let m = GainTableMap::parse(&tag(true, 2, 1, 1, 2, 1, 1.0, &u16s), true, 2).unwrap();
        assert_eq!(&m.gains[..], [1.0, 3.0]);
        // Half floats ignore GainMin and GainMax.
        let halves: Vec<u8> = [0x3c00u16, 0x4100, 0x0000].iter().flat_map(|v| v.to_le_bytes()).collect();
        let m = GainTableMap::parse(&tag(false, 2, 1, 1, 3, 2, 1.0, &halves), false, 2).unwrap();
        assert_eq!(&m.gains[..], [1.0, 2.5, 0.0]);
        let m = GainTableMap::parse(&tag(false, 2, 1, 1, 2, 3, 1.0, &floats(false, &[0.25, 4.0])), false, 2).unwrap();
        assert_eq!(&m.gains[..], [0.25, 4.0]);
    }

    #[test]
    fn rejects_what_does_not_fit() {
        let ok = tag(false, 1, 1, 1, 2, 3, 1.0, &floats(false, &[1.0, 1.0]));
        assert!(GainTableMap::parse(&ok, false, 1).is_ok());
        assert!(GainTableMap::parse(&ok[..ok.len() - 1], false, 1).is_err(), "truncated");
        assert!(GainTableMap::parse(&ok[..40], false, 1).is_err(), "no header");
        assert!(GainTableMap::parse(&ok, true, 1).is_err(), "other byte order");
        for g in [[-1.0, 1.0], [f32::NAN, 1.0], [f32::INFINITY, 1.0]] {
            assert!(GainTableMap::parse(&tag(false, 1, 1, 1, 2, 3, 1.0, &floats(false, &g)), false, 1).is_err());
        }
        assert!(GainTableMap::parse(&tag(false, 1, 0, 1, 2, 3, 1.0, &[]), false, 1).is_err(), "no tables");
        assert!(GainTableMap::parse(&tag(false, 1, 1 << 16, 1 << 16, 2, 3, 1.0, &[]), false, 1).is_err(), "huge");
        assert!(GainTableMap::parse(&tag(false, 2, 1, 1, 2, 4, 1.0, &[0; 16]), false, 2).is_err(), "data type");
        assert!(GainTableMap::parse(&tag(false, 2, 1, 1, 2, 0, 8.0, &[0; 2]), false, 2).is_err(), "gamma");
    }

    #[test]
    fn the_written_tag_parses_back() {
        let data = floats(true, &[0.5, 1.0, 1.5, 2.0]);
        let m = GainTableMap::parse(&tag(true, 1, 1, 2, 2, 3, 1.0, &data), true, 1).unwrap();
        let back = GainTableMap::parse(&m.to_tag_v2(), false, 2).unwrap();
        assert_eq!(back, GainTableMap { version: 2, ..m });
    }

    #[test]
    fn gains_interpolate_between_tables_and_entries() {
        // 2 x 2 tables of 2 entries: table (r, c) holds [10 r + c, 10 r + c + 100].
        let gains: Vec<f32> = [0.0f32, 100.0, 1.0, 101.0, 10.0, 110.0, 11.0, 111.0].to_vec();
        let mut m = GainTableMap::parse(&tag(false, 1, 2, 2, 2, 3, 1.0, &floats(false, &gains)), false, 1).unwrap();
        (m.origin_v, m.origin_h, m.spacing_v, m.spacing_h) = (0.25, 0.25, 0.5, 0.5);
        // At a table centre and the first entry.
        assert_eq!(m.gain_at(0.25, 0.25, 0.0), 0.0);
        assert_eq!(m.gain_at(0.75, 0.25, 0.0), 1.0);
        assert_eq!(m.gain_at(0.25, 0.75, 0.0), 10.0);
        // Halfway between the four tables, and halfway between the two entries (index 0.5 of 2).
        assert_eq!(m.gain_at(0.5, 0.5, 0.25), (0.0 + 1.0 + 10.0 + 11.0) / 4.0 + 50.0);
        // Outside the map the edge values are repeated; the index stops at the last entry.
        assert_eq!(m.gain_at(0.0, 0.0, 0.0), 0.0);
        assert_eq!(m.gain_at(1.0, 1.0, 1.0), 111.0);
        assert_eq!(m.gain_at(-3.0, 0.25, 0.5), 100.0);
    }

    #[test]
    fn the_table_input_weighs_channels_extremes_and_gamma() {
        let gains = floats(false, &[1.0, 1.0]);
        let mut m = GainTableMap::parse(&tag(false, 1, 1, 1, 2, 3, 1.0, &gains), false, 1).unwrap();
        m.input_weights = [0.1, 0.2, 0.3, 0.4, 0.5];
        let want = 0.1 * 0.2 + 0.2 * 0.4 + 0.3 * 0.1 + 0.4 * 0.1 + 0.5 * 0.4;
        assert!((m.table_input([0.2, 0.4, 0.1]) - want).abs() < 1e-6);
        assert_eq!(m.table_input([9.0, 9.0, 9.0]), 1.0);
        assert_eq!(m.table_input([-9.0, 0.0, 0.0]), 0.0);
        assert_eq!(m.table_input([f32::NAN; 3]), 0.0);
        m.gamma = 2.0;
        assert!((m.table_input([0.2, 0.4, 0.1]) - want * want).abs() < 1e-6);
    }
}
