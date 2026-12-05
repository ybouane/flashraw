//! Extraction of the lens calibration cameras embed in their raw files (the values are kept
//! as stored; `flashraw::lens` interprets them).
//!
//! Everything here is optional information: a missing, short or oversized entry yields
//! `None` (or an empty vector) and never an error, so that damaged calibration cannot stop
//! a file from decoding.

use flashraw_core::tiff::{Entry, Ifd, Tiff, TiffOptions, parse_ifd_at, type_size};
use flashraw_core::{ByteOrder, EmbeddedLensData, FujiLensData, NikonLensData, OlympusLensData};
use flashraw_core::{PanasonicLensData, SonyLensData};

/// Longest table kept from one entry (the real ones have at most 64 values).
const MAX_VALUES: usize = 256;
/// Longest Nikon block kept (the real ones are about 200 bytes).
const MAX_BLOCK: usize = 4096;

/// The 16-bit words of an entry, in the entry's byte order; empty when oversized.
fn words(e: Option<&Entry>) -> Vec<i16> {
    let Some(e) = e else { return Vec::new() };
    let b = e.bytes();
    if b.len() / 2 > MAX_VALUES {
        return Vec::new();
    }
    b.chunks_exact(2).map(|c| e.order.u16([c[0], c[1]]) as i16).collect()
}

/// The `(numerator, denominator)` pairs of a rational entry.
fn rationals(e: Option<&Entry>) -> Vec<(i32, i32)> {
    let Some(e) = e else { return Vec::new() };
    let b = e.bytes();
    if type_size(e.typ) != 8 || b.len() / 8 > MAX_VALUES {
        return Vec::new();
    }
    b.chunks_exact(8)
        .map(|c| (e.order.u32([c[0], c[1], c[2], c[3]]) as i32, e.order.u32([c[4], c[5], c[6], c[7]]) as i32))
        .collect()
}

/// Sony ARW: the correction tables of the raw image directory, else those of the decrypted
/// SR2 directory (`sr2`: tag and 16-bit words), which hold the same values where a file has
/// both.
pub(crate) fn sony(raw: &Ifd, sr2: &[(u16, Vec<u16>)]) -> Option<EmbeddedLensData> {
    let setting = |tag| raw.get(tag).and_then(|e| e.u16(0));
    let mut data = SonyLensData::default();
    let mut from_sr2 = false;
    let mut table = |tag, fallback| {
        let own = words(raw.get(tag));
        if !own.is_empty() {
            return own;
        }
        let Some((_, v)) = sr2.iter().find(|e| e.0 == fallback) else { return own };
        // The count says how many of the words are used: the rest is padding.
        let used = v.first().map_or(0, |&n| usize::from(n) + 1).min(v.len());
        from_sr2 = true;
        v[..used].iter().map(|&w| w as i16).collect()
    };
    data.distortion = table(0x7037, 0x7982);
    data.chromatic_aberration = table(0x7035, 0x7980);
    data.vignetting = table(0x7032, 0x797D);
    data.from_sr2 = from_sr2;
    data.distortion_setting = setting(0x7036);
    data.chromatic_aberration_setting = setting(0x7034);
    data.vignetting_setting = setting(0x7031);
    let present = !(data.distortion.is_empty() && data.chromatic_aberration.is_empty() && data.vignetting.is_empty());
    present.then_some(EmbeddedLensData::Sony(data))
}

/// Panasonic RW2 / Leica RWL: `DistortionInfo` and the block holding the aberration table.
pub(crate) fn panasonic(ifd0: &Ifd) -> Option<EmbeddedLensData> {
    // Both blocks are stored as untyped bytes holding little-endian words.
    let le = |tag| {
        let b = ifd0.get(tag).map(|e| e.bytes()).unwrap_or_default();
        if b.len() / 2 > MAX_VALUES {
            return Vec::new();
        }
        b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect::<Vec<i16>>()
    };
    let mut data = PanasonicLensData::default();
    data.distortion_info = le(0x0119);
    data.aberration_info = le(0x011B);
    let present = !(data.distortion_info.is_empty() && data.aberration_info.is_empty());
    present.then_some(EmbeddedLensData::Panasonic(data))
}

/// Olympus / OM System ORF: the `ImageProcessing` directory of the maker note.
pub(crate) fn olympus(processing: &Ifd) -> Option<EmbeddedLensData> {
    let floats = |tag| {
        processing
            .get(tag)
            .filter(|e| e.len() <= MAX_VALUES)
            .map(|e| (0..e.len()).filter_map(|i| e.f32(i)).collect::<Vec<f32>>())
            .unwrap_or_default()
    };
    let size = |tag| processing.u32(tag).filter(|&v| v > 0 && v <= 65_535);
    let mut data = OlympusLensData::default();
    data.distortion = floats(0x150A);
    data.chromatic_aberration = floats(0x150C);
    data.image_size = size(0x0614).zip(size(0x0615));
    let present = !(data.distortion.is_empty() && data.chromatic_aberration.is_empty());
    present.then_some(EmbeddedLensData::Olympus(data))
}

/// Fujifilm RAF: the tables of the raw image directory of the sensor section.
pub(crate) fn fuji(raw: &Ifd) -> Option<FujiLensData> {
    let mut data = FujiLensData::default();
    data.distortion = rationals(raw.get(0xF00B));
    data.chromatic_aberration = rationals(raw.get(0xF00F));
    data.vignetting = rationals(raw.get(0xF010));
    data.crop_mode = None;
    let present = !(data.distortion.is_empty() && data.chromatic_aberration.is_empty() && data.vignetting.is_empty());
    present.then_some(data)
}

/// Nikon NEF: the content of the `NikonNEFInfo` tag (0xC7D5): `"Nikon\0"`, a version and a
/// TIFF structure with its own byte order and offsets.
pub(crate) fn nikon(blob: &[u8]) -> Option<EmbeddedLensData> {
    const TIFF_AT: usize = 10;
    if !blob.starts_with(b"Nikon\0") {
        return None;
    }
    let inner = blob.get(TIFF_AT..)?;
    let order = match inner.get(..2)? {
        b"II" => ByteOrder::Little,
        b"MM" => ByteOrder::Big,
        _ => return None,
    };
    let at = order.u32(inner.get(4..8)?.try_into().ok()?);
    let opts = TiffOptions { follow_sub_ifds: false, lenient: true, ..TiffOptions::default() };
    let ifd = parse_ifd_at(inner, order, at, opts).ok()?;
    let block =
        |tag| ifd.get(tag).map(|e| e.bytes()).filter(|b| b.len() <= MAX_BLOCK).map(<[u8]>::to_vec).unwrap_or_default();
    let mut data = NikonLensData::default();
    data.big_endian = order == ByteOrder::Big;
    data.distortion = block(0x0005);
    data.vignetting = block(0x0006);
    data.chromatic_aberration = block(0x0007);
    data.center = block(0x0008);
    data.other = block(0x000E);
    let present = !(data.distortion.is_empty() && data.vignetting.is_empty() && data.chromatic_aberration.is_empty());
    present.then_some(EmbeddedLensData::Nikon(data))
}

/// The `NikonNEFInfo` of a parsed NEF.
pub(crate) fn nikon_from(tiff: &Tiff) -> Option<EmbeddedLensData> {
    nikon(tiff.find_entry(0xC7D5)?.bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A little-endian directory at offset 0 of `(tag, type, count, value bytes)` entries.
    fn directory(entries: &[(u16, u16, u32, Vec<u8>)]) -> Vec<u8> {
        let mut head = (entries.len() as u16).to_le_bytes().to_vec();
        let mut data = Vec::<u8>::new();
        let data_at = 2 + entries.len() * 12 + 4;
        for (tag, typ, count, value) in entries {
            head.extend(tag.to_le_bytes());
            head.extend(typ.to_le_bytes());
            head.extend(count.to_le_bytes());
            if value.len() <= 4 {
                let mut v = value.clone();
                v.resize(4, 0);
                head.extend(v);
            } else {
                head.extend(((data_at + data.len()) as u32).to_le_bytes());
                data.extend(value);
            }
        }
        head.extend([0; 4]);
        head.extend(data);
        head
    }

    fn le16(v: &[i16]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn sony_keeps_the_stored_tables() {
        let d = directory(&[(0x7036, 3, 1, le16(&[17])), (0x7037, 8, 4, le16(&[3, 5, -7, 9]))]);
        let ifd = parse_ifd_at(&d, ByteOrder::Little, 0, TiffOptions::default()).unwrap();
        let Some(EmbeddedLensData::Sony(s)) = sony(&ifd, &[]) else { panic!("no data") };
        assert!(!s.from_sr2);
        assert_eq!(s.distortion, [3, 5, -7, 9]);
        assert_eq!((s.distortion_setting, s.vignetting.len()), (Some(17), 0));
        let none = directory(&[(0x100, 3, 1, le16(&[1]))]);
        let none = parse_ifd_at(&none, ByteOrder::Little, 0, TiffOptions::default()).unwrap();
        assert!(sony(&none, &[]).is_none());
        // The SR2 tables stand in where the raw directory has none, cut to their count.
        let sr2 = [(0x7982, vec![3, 5, 0xFFF9, 9, 0, 0]), (0x797D, vec![2, 0, 8192])];
        let Some(EmbeddedLensData::Sony(s)) = sony(&none, &sr2) else { panic!("no data") };
        assert_eq!((s.distortion, s.vignetting, s.from_sr2), (vec![3, 5, -7, 9], vec![2, 0, 8192], true));
        assert!(s.chromatic_aberration.is_empty());
        // The raw directory's own tables come first.
        let Some(EmbeddedLensData::Sony(s)) = sony(&ifd, &sr2) else { panic!("no data") };
        assert_eq!(s.distortion, [3, 5, -7, 9]);
    }

    #[test]
    fn nikon_reads_its_own_structure() {
        let entry = vec![b'0', b'1', b'0', b'0', 3, 0, 0, 0];
        // Directory offsets count from the inner TIFF header, so shift the value offset by 8.
        let mut dir = directory(&[(0x0005, 7, 8, entry.clone())]);
        let at = u32::from_le_bytes(dir[10..14].try_into().unwrap()) + 8;
        dir[10..14].copy_from_slice(&at.to_le_bytes());
        let mut blob = b"Nikon\0\0\x01\x03\0II*\0\x08\0\0\0".to_vec();
        blob.extend(dir);
        let Some(EmbeddedLensData::Nikon(n)) = nikon(&blob) else { panic!("no data") };
        assert_eq!(n.distortion, entry);
        assert!(!n.big_endian && n.center.is_empty());
        for cut in 0..blob.len() {
            let _ = nikon(&blob[..cut]);
        }
        assert!(nikon(b"Nikon\0\0\x01\x03\0XX").is_none());
    }

    #[test]
    fn oversized_tables_are_dropped() {
        let d = directory(&[(0x7037, 8, 600, le16(&vec![1; 600]))]);
        let ifd = parse_ifd_at(&d, ByteOrder::Little, 0, TiffOptions::default()).unwrap();
        assert!(sony(&ifd, &[]).is_none());
    }
}
