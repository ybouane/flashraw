//! Four entropy-coded streams read side by side on one core.
//!
//! In one stream every sample waits for the one before it, because only its length says where the next
//! begins. That wait, not the arithmetic, is most of the time, so a core has room for several streams.
//! Two things keep them all moving: the table gives only lengths and so stays small, and the difference
//! is worked out from them without a branch, whatever its length.

use super::{BitPumpMsb, LjpegHeader, LjpegOptions, decode_row, initial_prediction, unstuff_scan};
use flashraw_core::Result;
use flashraw_core::huffman::{DiffLengths, LENGTH_BITS};

/// Streams read side by side.
pub const LANES: usize = 4;
/// The most bits a sample can take with a [`DiffLengths`] table: a 12-bit code and 15 bits of difference.
pub(crate) const MAX_SAMPLE_BITS: usize = 27;

/// Where one stream stands. The bits are left-aligned; those past `bits` may already hold data.
#[derive(Clone, Copy)]
pub(crate) struct Lane {
    pos: usize,
    cache: u64,
    bits: u32,
}

impl Lane {
    /// Stands at `bit`, with nothing read yet. The first [`Lane::refill`] needs 16 bytes there.
    #[inline(always)]
    pub(crate) fn at(data: &[u8], bit: u64) -> Lane {
        let byte = (bit / 8) as usize;
        let skip = (bit % 8) as u32;
        let cache = word(data, byte) << skip;
        Lane { pos: byte + 7, cache: cache & !0 << (8 + skip), bits: 56 - skip }
    }

    pub(crate) fn position(&self) -> u64 {
        self.pos as u64 * 8 - u64::from(self.bits)
    }

    /// Tops the bits up to at least 56, enough for two samples.
    #[inline(always)]
    pub(crate) fn refill(&mut self, data: &[u8]) {
        self.cache |= word(data, self.pos) >> self.bits;
        self.pos += ((63 - self.bits) >> 3) as usize;
        self.bits |= 56;
    }

    #[inline(always)]
    fn pair(&mut self, data: &[u8], table: &DiffLengths, out: &mut [u16]) {
        self.refill(data);
        out[0] = self.difference(table);
        out[1] = self.difference(table);
    }

    /// [`Lane::pair`] from two tables. True when either met bits that are no code.
    #[inline(always)]
    fn checked_pair(&mut self, data: &[u8], tables: [&DiffLengths; 2], out: &mut [u16]) -> bool {
        self.refill(data);
        let first = self.entry(tables[0]) == 0;
        out[0] = self.difference(tables[0]);
        let second = self.entry(tables[1]) == 0;
        out[1] = self.difference(tables[1]);
        first | second
    }

    #[inline(always)]
    fn entry(&self, table: &DiffLengths) -> u32 {
        u32::from(table[(self.cache >> (64 - LENGTH_BITS)) as usize])
    }

    /// The next difference. Bits that are no code are not stepped over.
    #[inline(always)]
    fn difference(&mut self, table: &DiffLengths) -> u16 {
        let entry = self.entry(table);
        // Code and difference together; the code; the difference.
        let (total, code, length) = (entry & 63, entry >> 6 & 31, entry >> 11);
        let rest = self.cache << code;
        let value = (rest >> 1 >> (63 - length)) as u32;
        // A leading zero marks a negative one.
        let positive = (rest >> 63) as u32;
        let lowest = positive.wrapping_sub(1) & ((1 << length) - 1);
        self.cache <<= total;
        self.bits = self.bits.wrapping_sub(total);
        value.wrapping_sub(lowest) as u16
    }
}

#[inline(always)]
fn word(data: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(*data[at..].first_chunk::<8>().unwrap())
}

/// One tile being decoded.
struct Tile {
    hdr: LjpegHeader,
    data: super::Unstuffed,
    lengths: Box<DiffLengths>,
}

impl Tile {
    /// `None` for a tile that is not plain: four components of one table, each from its left neighbour.
    fn new(data: &[u8], opts: LjpegOptions) -> Option<Tile> {
        let hdr = LjpegHeader::parse(data, opts).ok()?;
        let one_table = hdr.table_ids.iter().all(|id| *id == hdr.table_ids[0]);
        let plain = hdr.clrs == 4 && hdr.sraw == 0 && hdr.predictor == 1 && hdr.restart_interval == 0;
        if !(plain && one_table && hdr.tables.len() == 4) {
            return None;
        }
        let lengths = hdr.tables[0].diff_lengths()?;
        let data = unstuff_scan(data.get(hdr.scan_offset..)?, false);
        Some(Tile { hdr, data, lengths })
    }
}

/// Decode four lossless JPEG tiles of the same size, each of four interleaved components, together.
/// `sink(tile, row, samples)` gets every row, those of one tile in order. Says which tiles came out
/// whole; the others, and all four when this is `None`, are for [`super::decode_rows`] from the start.
pub fn decode_four<F>(data: [&[u8]; LANES], opts: LjpegOptions, mut sink: F) -> Result<Option<[bool; LANES]>>
where
    F: FnMut(usize, usize, &[u16]),
{
    let tiles = data.map(|data| Tile::new(data, opts));
    let [Some(a), Some(b), Some(c), Some(d)] = &tiles else { return Ok(None) };
    let tiles = [a, b, c, d];
    let (row_len, rows) = (a.hdr.row_len(), a.hdr.height as usize);
    if tiles.iter().any(|tile| (tile.hdr.row_len(), tile.hdr.height as usize) != (row_len, rows)) {
        return Ok(None);
    }
    let streams = tiles.map(|tile| tile.data.segment(0));
    // Tiles of one photo have the same table: one copy keeps it in the cache.
    let tables = tiles.map(|tile| if tile.lengths == a.lengths { &*a.lengths } else { &*tile.lengths });
    // Until here a row cannot run out of data, whatever it holds.
    let row_bytes = (row_len * MAX_SAMPLE_BITS).div_ceil(8) + 32;
    let stops = streams.map(|stream| stream.len().saturating_sub(row_bytes) as u64 * 8);

    let mut places = [0u64; LANES];
    let mut column = tiles.map(|tile| [initial_prediction(tile.hdr.bits); 4]);
    let mut samples: [Vec<u16>; LANES] = std::array::from_fn(|_| vec![0; row_len]);
    let mut done = 0;
    while done < rows && (0..LANES).all(|lane| places[lane] < stops[lane]) {
        if done % 16 == 0 {
            flashraw_core::cancel::check()?;
        }
        let mut lanes: [Lane; LANES] = std::array::from_fn(|lane| Lane::at(streams[lane], places[lane]));
        if differences(streams, tables, &mut lanes, samples.each_mut().map(|row| &mut row[..])) != 0 {
            // Somewhere the row holds no code: it is read again below, one tile at a time.
            break;
        }
        for (lane, row) in samples.iter_mut().enumerate() {
            add_up(row, &mut column[lane]);
            sink(lane, done, row);
            places[lane] = lanes[lane].position();
        }
        done += 1;
    }
    let mut whole = [true; LANES];
    for (lane, tile) in tiles.into_iter().enumerate() {
        let mut bits = BitPumpMsb::at_bit(streams[lane], places[lane]);
        let mut left = [0; 6];
        left[..4].copy_from_slice(&column[lane]);
        for row in done..rows {
            if row % 16 == 0 {
                flashraw_core::cancel::check()?;
            }
            if decode_row(&tile.hdr, true, &mut bits, &mut samples[lane], &[], row, &mut left).is_err() {
                whole[lane] = false;
                break;
            }
            sink(lane, row, &samples[lane]);
        }
    }
    Ok(Some(whole))
}

/// Differences to samples, each from the one four places before it, the first four from `column`.
fn add_up(row: &mut [u16], column: &mut [u16; 4]) {
    let mut left = [0; 4];
    for (k, four) in row.chunks_exact_mut(4).enumerate() {
        if k == 0 {
            left = *column;
        }
        for (left, sample) in left.iter_mut().zip(four.iter_mut()) {
            *left = left.wrapping_add(*sample);
            *sample = *left;
        }
        if k == 0 {
            *column = left;
        }
    }
}

/// Fills the four slices, alike in length and even, with the next differences of each stream. Says, a bit
/// for each, which streams stand at bits that are no code: those may have met them anywhere on the way,
/// and what they got is of no use.
#[inline(never)]
pub(crate) fn differences(
    data: [&[u8]; LANES],
    tables: [&DiffLengths; LANES],
    lanes: &mut [Lane; LANES],
    out: [&mut [u16]; LANES],
) -> u32 {
    // Written out lane by lane, so that each one's place stays in registers.
    let [mut a, mut b, mut c, mut d] = *lanes;
    let [oa, ob, oc, od] = out.map(|out| out.chunks_exact_mut(2));
    for (((oa, ob), oc), od) in oa.zip(ob).zip(oc).zip(od) {
        a.pair(data[0], tables[0], oa);
        b.pair(data[1], tables[1], ob);
        c.pair(data[2], tables[2], oc);
        d.pair(data[3], tables[3], od);
    }
    *lanes = [a, b, c, d];
    // Nothing moves a stream past bits that are no code, so it is enough to look where each one ended.
    (0..LANES).fold(0, |stuck, k| {
        let mut end = lanes[k];
        end.refill(data[k]);
        stuck | u32::from(end.entry(tables[k]) == 0) << k
    })
}

/// Like [`differences`] for units of `P` pairs whose places have tables of their own. True when any stream
/// met bits that are no code; what they all got is then of no use.
#[inline(never)]
pub(crate) fn unit_differences<const P: usize>(
    data: [&[u8]; LANES],
    tables: [[[&DiffLengths; 2]; P]; LANES],
    lanes: &mut [Lane; LANES],
    out: [&mut [u16]; LANES],
) -> bool {
    let [mut a, mut b, mut c, mut d] = *lanes;
    let mut bad = false;
    let [oa, ob, oc, od] = out.map(|out| out.chunks_exact_mut(2 * P));
    for (((oa, ob), oc), od) in oa.zip(ob).zip(oc).zip(od) {
        for p in 0..P {
            bad |= a.checked_pair(data[0], tables[0][p], &mut oa[2 * p..]);
            bad |= b.checked_pair(data[1], tables[1][p], &mut ob[2 * p..]);
            bad |= c.checked_pair(data[2], tables[2][p], &mut oc[2 * p..]);
            bad |= d.checked_pair(data[3], tables[3][p], &mut od[2 * p..]);
        }
    }
    *lanes = [a, b, c, d];
    bad
}

#[cfg(test)]
mod tests;
