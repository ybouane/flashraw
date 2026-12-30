//! Sony "lossless compressed" S and M sizes: YCbCr lossless JPEG tiles.
//!
//! Each tile is a three-component lossless JPEG (SOF3) whose luma is sampled 2x2 (4:2:0, medium size)
//! or 2x1 (4:2:2, small size). Samples are predicted from the left neighbour (or, at the start of a
//! row, from the first pixel of the previous MCU row); the first sample of a tile starts from
//! `2^(precision - 1)`. Chroma is centred on 16383.

use crate::ljpeg::lanes::{LANES, Lane, MAX_SAMPLE_BITS, unit_differences};
use crate::ljpeg::{LjpegHeader, LjpegOptions, unstuff_scan};
use flashraw_core::bits::{BitPumpJpeg, BitPumpMsb, BitRead};
use flashraw_core::huffman::{DiffLengths, HuffTable};
use flashraw_core::{Error, Result};

/// Weights of the colour differences in the YCbCr to RGB conversion (full-range JFIF).
const R_FROM_CR: f32 = 1.402;
const G_FROM_CB: f32 = 0.34414;
const G_FROM_CR: f32 = 0.71414;
const B_FROM_CB: f32 = 1.772;
/// Chroma samples are stored centred on this value.
const CHROMA_CENTRE: i32 = 16383;

/// Decode one tile into `tile_w * tile_h * 3` interleaved `[Y, Cb, Cr]` samples.
pub fn decode_tile(src: &[u8], tile_w: usize, tile_h: usize) -> Result<Vec<u16>> {
    let hdr = LjpegHeader::parse(src, LjpegOptions::default())?;
    if hdr.components.len() != 3 {
        return Err(Error::corrupt(format!("Sony YCbCr tile with {} components", hdr.components.len())));
    }
    if hdr.width as usize != tile_w || hdr.height as usize != tile_h || tile_w % 2 != 0 || tile_h % 2 != 0 {
        return Err(Error::corrupt(format!(
            "Sony YCbCr tile is {}x{}, expected {tile_w}x{tile_h}",
            hdr.width, hdr.height
        )));
    }
    if hdr.scan_offset > src.len() {
        return Err(Error::corrupt("Sony YCbCr: scan beyond data"));
    }
    let (lh, lv) = (hdr.components[0].h, hdr.components[0].v);
    let n_pos = match (lh, lv) {
        (2, 2) => 6,
        (2, 1) => 4,
        _ => return Err(Error::unsupported_compression("ARW", format!("YCbCr sampling {lh}x{lv}"))),
    };
    let missing = || Error::corrupt("Sony YCbCr: missing Huffman table");
    let ty = hdr.table(0).ok_or_else(missing)?;
    let tcb = hdr.table(n_pos - 2).ok_or_else(missing)?;
    let tcr = hdr.table(n_pos - 1).ok_or_else(missing)?;
    let base = 1i32 << (hdr.bits - 1);

    let mut out = vec![0u16; tile_w * tile_h * 3];
    let mut bits = BitPumpJpeg::new(&src[hdr.scan_offset..]);
    if n_pos == 6 {
        decode_420(&mut out, tile_w, tile_h, base, [ty, tcb, tcr], &mut bits)?;
    } else {
        decode_422(&mut out, tile_w, tile_h, base, [ty, tcb, tcr], &mut bits)?;
    }
    Ok(out)
}

/// [`decode_tile`] for four tiles side by side on one core. `sink(tile, row, samples)` gets every row, those of
/// one tile in order. False when any of them is not an ordinary whole tile, or they differ in kind: then what
/// `sink` got is of no use, and each is for [`decode_tile`], which says what is wrong.
pub fn decode_four<F>(src: [&[u8]; LANES], tile_w: usize, tile_h: usize, sink: F) -> Result<bool>
where
    F: FnMut(usize, usize, &[u16]),
{
    let headers = src.map(|src| LjpegHeader::parse(src, LjpegOptions::default()).ok());
    let [Some(a), Some(b), Some(c), Some(d)] = &headers else { return Ok(false) };
    let headers = [a, b, c, d];
    let ordinary = |hdr: &&LjpegHeader| {
        let sampling = hdr.components.first().map(|luma| (luma.h, luma.v));
        hdr.components.len() == 3
            && (hdr.width as usize, hdr.height as usize) == (tile_w, tile_h)
            && matches!(sampling, Some((2, 1 | 2)))
            && sampling == a.components.first().map(|luma| (luma.h, luma.v))
    };
    if !headers.iter().all(ordinary) || tile_w % 2 != 0 || tile_h % 2 != 0 {
        return Ok(false);
    }
    if a.components[0].v == 2 {
        four::<3, F>(src, headers, tile_w, tile_h, rebuild_420, sink)
    } else {
        four::<2, F>(src, headers, tile_w, tile_h, rebuild_422, sink)
    }
}

/// Samples of one row of units from their differences: the rows it covers, what its first unit is predicted
/// from, the differences.
type Rebuild = fn(&mut [u16], [u16; 3], &[u16]);

/// [`decode_four`] for units of `P` pairs, which cover `P - 1` rows.
fn four<const P: usize, F>(
    src: [&[u8]; LANES],
    headers: [&LjpegHeader; LANES],
    w: usize,
    h: usize,
    rebuild: Rebuild,
    mut sink: F,
) -> Result<bool>
where
    F: FnMut(usize, usize, &[u16]),
{
    let mut scans = Vec::with_capacity(LANES);
    let mut lengths: Vec<[Box<DiffLengths>; 3]> = Vec::with_capacity(LANES);
    for (src, hdr) in src.iter().zip(headers) {
        let place = |i: usize| hdr.table(i)?.diff_lengths();
        let (Some(scan), Some(y), Some(cb), Some(cr)) =
            (src.get(hdr.scan_offset..), place(0), place(2 * P - 2), place(2 * P - 1))
        else {
            return Ok(false);
        };
        scans.push(unstuff_scan(scan, false));
        lengths.push([y, cb, cr]);
    }
    let data: [&[u8]; LANES] = std::array::from_fn(|lane| scans[lane].segment(0));
    // Tables that are alike are read from one copy, which keeps them in the cache.
    let shared = |table: &DiffLengths| -> &DiffLengths {
        lengths.iter().flatten().find(|other| ***other == *table).map_or(&lengths[0][0], |table| table)
    };
    let tables: [[[&DiffLengths; 2]; P]; LANES] = std::array::from_fn(|lane| {
        let [y, cb, cr] = &lengths[lane];
        std::array::from_fn(|p| if p + 1 < P { [shared(y); 2] } else { [shared(cb), shared(cr)] })
    });

    let (rows, per_row) = (P - 1, w * P);
    // Until here a row of units cannot run out of data, whatever it holds.
    let most = (per_row * MAX_SAMPLE_BITS).div_ceil(8) + 32;
    let mut places = [0u64; LANES];
    let mut diffs: [Vec<u16>; LANES] = std::array::from_fn(|_| vec![0; per_row]);
    let mut out: [Vec<u16>; LANES] = std::array::from_fn(|_| vec![0; w * rows * 3]);
    // The first unit of a row follows the first pixel of the row of units above.
    let mut starts = headers.map(|hdr| [(1u32 << (hdr.bits - 1)) as u16; 3]);
    for r in (0..h).step_by(rows) {
        if r % 16 == 0 {
            flashraw_core::cancel::check()?;
        }
        if (0..LANES).all(|lane| places[lane] / 8 + most as u64 <= data[lane].len() as u64) {
            let mut lanes: [Lane; LANES] = std::array::from_fn(|lane| Lane::at(data[lane], places[lane]));
            if unit_differences(data, tables, &mut lanes, diffs.each_mut().map(|diffs| &mut diffs[..])) {
                return Ok(false);
            }
            places = lanes.map(|lane| lane.position());
        } else {
            for lane in 0..LANES {
                let mut bits = BitPumpMsb::at_bit(data[lane], places[lane]);
                let hdr = headers[lane];
                for (i, diff) in diffs[lane].iter_mut().enumerate() {
                    let Some(table) = hdr.table(i % (2 * P)) else { return Ok(false) };
                    let Ok(d) = table.decode_diff(&mut bits) else { return Ok(false) };
                    *diff = d as u16;
                }
                places[lane] = bits.bit_position();
                if places[lane] > data[lane].len() as u64 * 8 {
                    return Ok(false);
                }
            }
        }
        for (lane, out) in out.iter_mut().enumerate() {
            rebuild(out, starts[lane], &diffs[lane]);
            starts[lane] = [out[0], out[1], out[2]];
            out.chunks_exact(w * 3).enumerate().for_each(|(k, row)| sink(lane, r + k, row));
        }
    }
    Ok(true)
}

/// Two rows from units of four luma differences and one of each chroma.
fn rebuild_420(out: &mut [u16], start: [u16; 3], diffs: &[u16]) {
    let [mut top_y, mut cb, mut cr] = start;
    let mut bottom_y = None;
    let (top, bottom) = out.split_at_mut(out.len() / 2);
    for ((d, top), bottom) in diffs.chunks_exact(6).zip(top.chunks_exact_mut(6)).zip(bottom.chunks_exact_mut(6)) {
        let y1 = top_y.wrapping_add(d[0]);
        let y2 = y1.wrapping_add(d[1]);
        let y3 = bottom_y.unwrap_or(y1).wrapping_add(d[2]);
        let y4 = y3.wrapping_add(d[3]);
        cb = cb.wrapping_add(d[4]);
        cr = cr.wrapping_add(d[5]);
        (top_y, bottom_y) = (y2, Some(y4));
        top.copy_from_slice(&[y1, cb, cr, y2, cb, cr]);
        bottom.copy_from_slice(&[y3, cb, cr, y4, cb, cr]);
    }
}

/// One row from units of two luma differences and one of each chroma.
fn rebuild_422(out: &mut [u16], start: [u16; 3], diffs: &[u16]) {
    let [mut y, mut cb, mut cr] = start;
    for (d, out) in diffs.chunks_exact(4).zip(out.chunks_exact_mut(6)) {
        let first = y.wrapping_add(d[0]);
        y = first.wrapping_add(d[1]);
        cb = cb.wrapping_add(d[2]);
        cr = cr.wrapping_add(d[3]);
        out.copy_from_slice(&[first, cb, cr, y, cb, cr]);
    }
}

/// Zero padding past the end of the entropy data that is tolerated: what one MCU can need at
/// most (`n_pos` codes of at most 16 + 16 bits) plus the 8 bytes the bit reader looks ahead.
fn overrun_allowance(n_pos: usize) -> usize {
    n_pos * 4 + 8
}

/// A tile whose reader has run further past the data than `limit` bytes is truncated.
#[inline(always)]
fn check_overrun(bits: &BitPumpJpeg, limit: usize) -> Result<()> {
    if bits.overrun() > limit { Err(Error::corrupt("truncated Sony YCbCr tile")) } else { Ok(()) }
}

fn decode_420(
    out: &mut [u16],
    w: usize,
    h: usize,
    base: i32,
    [ty, tcb, tcr]: [&HuffTable; 3],
    bits: &mut BitPumpJpeg,
) -> Result<()> {
    let stride = w * 3;
    let limit = overrun_allowance(6);
    let mut pred = [base; 3];
    for r in (0..h).step_by(2) {
        let top = r * stride;
        let bot = top + stride;
        for c in (0..w).step_by(2) {
            let o = c * 3;
            let (p1, p3);
            if c == 0 {
                if r > 0 {
                    let above = top - 2 * stride;
                    pred = [out[above] as i32, out[above + 1] as i32, out[above + 2] as i32];
                }
                p1 = pred[0];
                p3 = None;
            } else {
                // Left MCU: y2 on the top row, y4 on the bottom row, chroma on the top row.
                p1 = out[top + o - 3] as i32;
                p3 = Some(out[bot + o - 3] as i32);
                pred[1] = out[top + o - 2] as i32;
                pred[2] = out[top + o - 1] as i32;
            }
            let y1 = p1.wrapping_add(ty.decode_diff(bits)?);
            let y2 = y1.wrapping_add(ty.decode_diff(bits)?);
            let y3 = p3.unwrap_or(y1).wrapping_add(ty.decode_diff(bits)?);
            let y4 = y3.wrapping_add(ty.decode_diff(bits)?);
            let cb = pred[1].wrapping_add(tcb.decode_diff(bits)?);
            let cr = pred[2].wrapping_add(tcr.decode_diff(bits)?);
            let px = [(y1, top + o), (y2, top + o + 3), (y3, bot + o), (y4, bot + o + 3)];
            for (y, i) in px {
                out[i] = y as u16;
                out[i + 1] = cb as u16;
                out[i + 2] = cr as u16;
            }
        }
        check_overrun(bits, limit)?;
    }
    check_overrun(bits, limit)
}

fn decode_422(
    out: &mut [u16],
    w: usize,
    h: usize,
    base: i32,
    [ty, tcb, tcr]: [&HuffTable; 3],
    bits: &mut BitPumpJpeg,
) -> Result<()> {
    let stride = w * 3;
    let limit = overrun_allowance(4);
    let mut pred = [base; 3];
    for r in 0..h {
        let row = r * stride;
        for c in (0..w).step_by(2) {
            let o = row + c * 3;
            if c == 0 {
                if r > 0 {
                    let above = o - stride;
                    pred = [out[above] as i32, out[above + 1] as i32, out[above + 2] as i32];
                }
            } else {
                pred = [out[o - 3] as i32, out[o - 2] as i32, out[o - 1] as i32];
            }
            let y1 = pred[0].wrapping_add(ty.decode_diff(bits)?);
            let y2 = y1.wrapping_add(ty.decode_diff(bits)?);
            let cb = pred[1].wrapping_add(tcb.decode_diff(bits)?);
            let cr = pred[2].wrapping_add(tcr.decode_diff(bits)?);
            out[o] = y1 as u16;
            out[o + 1] = cb as u16;
            out[o + 2] = cr as u16;
            out[o + 3] = y2 as u16;
            out[o + 4] = cb as u16;
            out[o + 5] = cr as u16;
        }
        check_overrun(bits, limit)?;
    }
    check_overrun(bits, limit)
}

/// Convert one YCbCr sample (chroma centred on 16383) to clamped 16-bit RGB.
#[inline]
pub fn to_rgb(y: u16, cb: u16, cr: u16) -> [u16; 3] {
    let luma = f32::from(y);
    let blue_diff = (i32::from(cb) - CHROMA_CENTRE) as f32;
    let red_diff = (i32::from(cr) - CHROMA_CENTRE) as f32;
    let red = luma + R_FROM_CR * red_diff;
    let green = (luma - G_FROM_CB * blue_diff) - G_FROM_CR * red_diff;
    let blue = luma + B_FROM_CB * blue_diff;
    [clamp16(red), clamp16(green), clamp16(blue)]
}

#[inline(always)]
fn clamp16(q: f32) -> u16 {
    // NaN cannot occur (finite inputs); values are truncated toward zero.
    q.clamp(0.0, 65535.0) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_clamps_and_centres() {
        assert_eq!(to_rgb(1000, 16383, 16383), [1000, 1000, 1000]);
        assert_eq!(to_rgb(65535, 65535, 65535), [65535, 13518, 65535]);
        let low = to_rgb(0, 0, 0);
        assert!(low[0] == 0 && low[1] > 0 && low[2] == 0);
    }

    /// 5-bit flat code (symbol = category): an all-zero body decodes symbol 0 (diff 0) everywhere,
    /// so every sample equals the initial predictor.
    fn stream(w: u16, h: u16, hs: u8, body: &[u8]) -> Vec<u8> {
        let mut o = vec![0xFF, 0xD8, 0xFF, 0xC3, 0, 17, 16];
        o.extend(h.to_be_bytes());
        o.extend(w.to_be_bytes());
        o.extend([3, 1, hs << 4 | if hs == 2 { 2 } else { 1 }, 0, 2, 0x11, 0, 3, 0x11, 0]);
        let mut counts = [0u8; 16];
        counts[4] = 17;
        o.extend([0xFF, 0xC4, 0, 36, 0]);
        o.extend(counts);
        o.extend(0u8..17);
        o.extend([0xFF, 0xDA, 0, 12, 3, 1, 0, 2, 0, 3, 0, 1, 0, 0]);
        o.extend_from_slice(body);
        o.extend([0xFF, 0xD9]);
        o
    }

    #[test]
    fn flat_stream_gives_initial_predictor() {
        let out = decode_tile(&stream(4, 4, 2, &[0; 16]), 4, 4).unwrap();
        assert_eq!(out.len(), 48);
        assert!(out.iter().all(|&v| v == 32768));
    }

    #[test]
    fn rejects_bad_geometry_and_truncation() {
        assert!(decode_tile(&stream(4, 4, 2, &[0; 16]), 6, 4).is_err());
        assert!(decode_tile(&stream(4, 4, 2, &[]), 4, 4).is_ok());
        assert!(decode_tile(&stream(2, 200, 2, &[]), 2, 200).is_err());
    }

    /// Four tiles together give what each gives alone, or are left to be read alone.
    #[test]
    fn four_tiles_match_one_at_a_time() {
        let mut r = crate::ljpeg::tests::Rng(0x5c_ca1e);
        let (w, h) = (34usize, 20usize);
        let (mut together, mut refused) = (0, 0);
        for round in 0..120 {
            let vertical = 1 + round % 2;
            let mut tiles: Vec<Vec<u8>> = (0..LANES)
                .map(|_| {
                    let (mut body, mut held, mut bits) = (vec![], 0u64, 0);
                    for _ in 0..w / 2 * h / vertical * (2 + 2 * vertical) {
                        // The flat code: five bits of length, then that many of difference.
                        let length = r.below([4, 12, 16][round % 3]);
                        held = held << (5 + length) | length << length | r.below(1 << length);
                        bits += 5 + length;
                        while bits >= 8 {
                            bits -= 8;
                            body.push((held >> bits) as u8);
                            if (held >> bits) as u8 == 0xFF {
                                body.push(0);
                            }
                        }
                    }
                    body.push((held << (8 - bits)) as u8 & 0xFE);
                    let mut tile = stream(w as u16, h as u16, 2, &body);
                    // The frame header's sampling of the first component.
                    assert_eq!(tile[13], 0x22);
                    tile[13] = 0x20 | vertical as u8;
                    tile
                })
                .collect();
            if round >= 30 {
                let tile = &mut tiles[r.below(LANES as u64) as usize];
                let at = 80 + r.below(tile.len() as u64 - 80) as usize;
                if round % 5 == 0 { tile.truncate(at) } else { tile[at] = r.next() as u8 }
            }
            let data: [&[u8]; LANES] = std::array::from_fn(|lane| &tiles[lane][..]);
            let mut four = vec![vec![]; LANES];
            let whole = decode_four(data, w, h, |lane, row, samples| {
                assert_eq!(four[lane].len(), row * w * 3);
                four[lane].extend_from_slice(samples);
            });
            if !whole.unwrap() {
                refused += 1;
                continue;
            }
            together += 1;
            for (four, data) in four.iter().zip(data) {
                assert!(*four == decode_tile(data, w, h).unwrap(), "round {round}");
            }
        }
        assert!(together >= 30 && refused > 5, "{together} together, {refused} refused");
    }
}
