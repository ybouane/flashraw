use super::*;
use crate::ljpeg::encoder::encode;
use crate::ljpeg::tests::Rng;
use crate::ljpeg::{decode_rows, unstuff};
use flashraw_core::bits::BitRead;
use flashraw_core::huffman::HuffTable;

/// Difference by difference, the same values and the same places as the ordinary table.
#[test]
fn differences_match_the_ordinary_table() {
    let mut r = Rng(0x1a2e5);
    // Sony's and Canon's tables, one of 12-bit codes and one that leaves many patterns without a code.
    let sources: [(&[u8], &[u8]); 4] = [
        (&[0, 1, 4, 2, 3, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0], &[7, 8, 6, 5, 9, 4, 10, 3, 11, 2, 0, 1, 12, 13, 14]),
        (&[0, 1, 4, 2, 3, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0], &[6, 4, 8, 5, 7, 3, 9, 0, 10, 2, 1, 12, 11, 13, 14]),
        (&[0, 0, 6, 3, 1, 1, 1, 1, 1, 0, 0, 2, 0, 0, 0, 0], &[6, 5, 7, 4, 8, 3, 2, 9, 1, 10, 0, 11, 12, 13, 14, 15]),
        (&[0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0, 15, 1]),
    ];
    for (counts, values) in sources {
        let table = HuffTable::from_counts(counts, values, true).unwrap();
        let lengths = table.diff_lengths().unwrap();
        let data: Vec<u8> = (0..40_000).map(|_| r.next() as u8).collect();
        let mut bit = 0;
        while bit < 39_000 * 8 {
            let mut one = BitPumpMsb::at_bit(&data, bit);
            let mut lane = Lane::at(&data, bit);
            for _ in 0..8 {
                one.refill_force();
                lane.refill(&data);
                let mut bad_one = false;
                let want = table.decode_diff_buffered(&mut one, &mut bad_one) as u16;
                let stuck = lane.entry(&lengths) == 0;
                let before = lane.position();
                let got = lane.difference(&lengths);
                assert_eq!(bad_one, stuck);
                if bad_one {
                    assert_eq!(lane.position(), before);
                    break;
                }
                assert_eq!((want, one.bit_position()), (got, lane.position()));
            }
            bit = one.bit_position().max(bit + 1);
        }
    }
    let long = HuffTable::from_counts(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], &[0, 1], true).unwrap();
    assert!(long.diff_lengths().is_none());
    let wide = HuffTable::from_counts(&[1, 1], &[0, 16], true).unwrap().diff_lengths().unwrap();
    assert!(wide[..2048].iter().all(|&entry| entry != 0) && wide[2048..].iter().all(|&entry| entry == 0));
}

/// The scan of `encode` again, with the table of Sony's tiles.
fn sony(width: usize, height: usize, samples: &[u16]) -> Vec<u8> {
    with_table([7, 8, 6, 5, 9, 4, 10, 3, 11, 2, 0, 1, 12, 13, 14], width, height, samples)
}

fn with_table(values: [u8; 15], width: usize, height: usize, samples: &[u16]) -> Vec<u8> {
    let counts = [0u8, 1, 4, 2, 3, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0];
    let mut codes = [(0u32, 0u32); 15];
    let (mut code, mut k) = (0, 0);
    for (length, &count) in counts.iter().enumerate() {
        for _ in 0..count {
            codes[usize::from(values[k])] = (code, length as u32 + 1);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xC4, 0, 34, 0];
    out.extend(counts);
    out.extend(values);
    let [h1, h0] = (height as u16).to_be_bytes();
    let [w1, w0] = (width as u16).to_be_bytes();
    out.extend([0xFF, 0xC3, 0, 20, 14, h1, h0, w1, w0, 4, 0, 0x11, 0, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    out.extend([0xFF, 0xDA, 0, 14, 4, 0, 0, 1, 0, 2, 0, 3, 0, 1, 0, 0]);
    let (mut held, mut bits) = (0u64, 0);
    let mut put = |value: u32, length: u32, out: &mut Vec<u8>| {
        held = held << length | u64::from(value);
        bits += length;
        while bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
            if (held >> bits) as u8 == 0xFF {
                out.push(0);
            }
        }
    };
    for (at, &sample) in samples.iter().enumerate() {
        let row = width * 4;
        let before = if at % row >= 4 {
            samples[at - 4]
        } else if at >= row {
            samples[at - row]
        } else {
            1 << 13
        };
        let d = i32::from(sample) - i32::from(before);
        let length = 32 - d.unsigned_abs().leading_zeros();
        let (code, bits) = codes[length as usize];
        put(code, bits, &mut out);
        put((d - i32::from(d < 0)) as u32 & ((1 << length) - 1), length, &mut out);
    }
    put(0x7F, 7, &mut out);
    out.extend([0xFF, 0xD9]);
    out
}

/// Four tiles together give what each gives alone, whole, cut short or damaged.
#[test]
fn four_tiles_match_one_at_a_time() {
    let mut r = Rng(0x711e5);
    let opts = LjpegOptions::default();
    let mut together = 0;
    for round in 0..160 {
        let (width, height) = (1 + r.next() as usize % 90, 1 + r.next() as usize % 60);
        let spread = [3, 60, 900, 16_000][round % 4];
        let mut tiles: Vec<Vec<u8>> = (0..LANES)
            .map(|_| {
                let samples: Vec<u16> =
                    (0..width * height * 4).map(|_| ((200 + r.next() % spread) as u16) & 0x3FFF).collect();
                // Nothing says that the tiles of a photo share a table, though Sony's do.
                let other = [6, 4, 8, 5, 7, 3, 9, 0, 10, 2, 1, 12, 11, 13, 14];
                match r.next() % 8 {
                    0 => with_table(other, width, height, &samples),
                    _ => sony(width, height, &samples),
                }
            })
            .collect();
        if round >= 40 {
            let tile = &mut tiles[r.next() as usize % LANES];
            let start = LjpegHeader::parse(tile, opts).unwrap().scan_offset;
            if round % 3 == 0 {
                tile.truncate(start + r.next() as usize % (tile.len() - start));
            } else {
                for _ in 0..1 + round % 5 {
                    let at = start + r.next() as usize % (tile.len() - start);
                    tile[at] = if round % 2 == 0 { 0xFE } else { r.next() as u8 };
                }
            }
        }
        let data: [&[u8]; LANES] = std::array::from_fn(|lane| &tiles[lane][..]);
        let mut got = vec![vec![]; LANES];
        let Some(whole) = decode_four(data, opts, |lane, row, samples| {
            assert_eq!(got[lane].len(), row * width * 4);
            got[lane].extend_from_slice(samples);
        })
        .unwrap() else {
            continue;
        };
        together += 1;
        for lane in 0..LANES {
            let mut want = vec![];
            let hdr = LjpegHeader::parse(data[lane], opts).unwrap();
            let alone = decode_rows(data[lane], &hdr, |_, row| {
                want.extend_from_slice(row);
                Ok(())
            });
            assert_eq!(alone.is_ok(), whole[lane], "round {round} tile {lane}");
            assert!(got[lane] == want, "round {round} tile {lane}");
        }
    }
    assert!(together > 100, "{together} of 160 read together");
}

/// Tiles this reader is not for are left alone.
#[test]
fn other_tiles_are_declined() {
    let opts = LjpegOptions::default();
    let samples = vec![100u16; 8 * 8 * 4];
    let plain = sony(8, 8, &samples);
    let other =
        [encode(16, 8, 2, 14, 1, &samples), encode(8, 8, 4, 14, 6, &samples), sony(8, 4, &samples[..8 * 4 * 4])];
    for other in other.iter().map(|tile| &tile[..]).chain([&plain[..20], &[]]) {
        assert!(decode_four([&plain, &plain, other, &plain], opts, |_, _, _| ()).unwrap().is_none());
    }
    assert_eq!(unstuff(&[1, 2]).segment(0).len(), 2);
}

/// A cancel is noticed where only the last rows are left to be read, too: here, all of them.
#[test]
fn a_cancelled_decode_delivers_nothing() {
    let tile = sony(1, 10, &[100; 10 * 4]);
    let token = flashraw_core::CancelToken::new();
    token.cancel();
    let mut rows = 0;
    let four = flashraw_core::cancel::scope(Some(&token), || {
        decode_four([&tile; LANES].map(|tile| &tile[..]), LjpegOptions::default(), |_, _, _| rows += 1)
    });
    assert!(matches!(four, Err(flashraw_core::Error::Cancelled)));
    assert_eq!(rows, 0);
}
