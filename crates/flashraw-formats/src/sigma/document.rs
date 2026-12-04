//! The complete CAMF calibration block of an X3F file ([`CamfDocument`]): every entry of
//! the decompressed block, with its name, version, byte ranges and typed views. All values
//! borrow from one shared buffer.
//!
//! The block is a sequence of entries, each with a 20-byte header: a signature `CMb` and a
//! kind byte, a version, the entry size, the offset of its name and the offset of its
//! value (both relative to the entry start, names NUL-terminated):
//! - `CMbT` text: a length and that many bytes;
//! - `CMbP` property list: a count, the offset of the string area, then `count` pairs of
//!   (key, value) string offsets relative to that area;
//! - `CMbM` matrix: element type, number of dimensions, data offset, then per dimension its
//!   size, the offset of its name and an index; the data follows;
//! - `CMbB` binary: the value bytes as they are;
//! - any other kind: kept as opaque bytes.

use super::Container;
use flashraw_codecs::x3f::CamfStream;
use flashraw_core::{Error, Result};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// Most entries read from one block.
const MAX_ENTRIES: usize = 1 << 16;
/// Most dimensions of a matrix.
pub const MAX_DIMENSIONS: usize = 8;
/// Largest decompressed block accepted (real blocks are a few MiB).
const MAX_BLOCK: usize = 256 << 20;

/// How much of the CAMF block an open reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum CamfMode {
    /// None of it: no calibration (white balance, colour matrix, black areas, shading) from
    /// the block.
    None,
    /// What the develop needs, decoded only as far as those entries reach (the default).
    #[default]
    Essential,
    /// The whole block, parsed into a [`CamfDocument`] at open.
    Full,
}

/// The kind of a CAMF entry (the fourth byte of its signature).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CamfKind {
    /// `CMbT`.
    Text,
    /// `CMbP`.
    Properties,
    /// `CMbM`.
    Matrix,
    /// `CMbB`.
    Binary,
    /// Any other signature starting with `CM`; the four bytes as stored.
    Unknown([u8; 4]),
}

impl CamfKind {
    /// `"text"`, `"properties"`, `"matrix"`, `"binary"` or `"unknown"`.
    pub fn name(self) -> &'static str {
        match self {
            CamfKind::Text => "text",
            CamfKind::Properties => "properties",
            CamfKind::Matrix => "matrix",
            CamfKind::Binary => "binary",
            CamfKind::Unknown(_) => "unknown",
        }
    }
}

/// One entry of the block. Offsets are into [`CamfDocument::data`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CamfEntry {
    pub kind: CamfKind,
    /// The entry's version word as stored (`0x00020000`: 2.0).
    pub version: u32,
    pub name: String,
    /// The whole entry.
    pub range: Range<usize>,
    /// Its value (from the value offset to the end of the entry).
    pub value: Range<usize>,
}

/// The numeric encoding of a matrix's elements, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CamfElement {
    /// Type 0.
    I16,
    /// Type 1.
    I32,
    /// Type 2.
    U32,
    /// Type 3.
    F32,
    /// Type 5.
    U8,
    /// Type 6.
    U16,
}

impl CamfElement {
    /// The element of a matrix type code, if it is a known one.
    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            0 => CamfElement::I16,
            1 => CamfElement::I32,
            2 => CamfElement::U32,
            3 => CamfElement::F32,
            5 => CamfElement::U8,
            6 => CamfElement::U16,
            _ => return None,
        })
    }

    /// Bytes per element.
    pub fn size(self) -> usize {
        match self {
            CamfElement::U8 => 1,
            CamfElement::I16 | CamfElement::U16 => 2,
            CamfElement::I32 | CamfElement::U32 | CamfElement::F32 => 4,
        }
    }

    /// `"i16"`, `"i32"`, `"u32"`, `"f32"`, `"u8"` or `"u16"`.
    pub fn name(self) -> &'static str {
        match self {
            CamfElement::I16 => "i16",
            CamfElement::I32 => "i32",
            CamfElement::U32 => "u32",
            CamfElement::F32 => "f32",
            CamfElement::U8 => "u8",
            CamfElement::U16 => "u16",
        }
    }

    /// The value of the element at the start of `b` (which holds at least [`Self::size`] bytes).
    #[inline]
    pub(super) fn to_f64(self, b: &[u8]) -> f64 {
        match self {
            CamfElement::U8 => b[0] as f64,
            CamfElement::I16 => i16::from_le_bytes([b[0], b[1]]) as f64,
            CamfElement::U16 => u16::from_le_bytes([b[0], b[1]]) as f64,
            CamfElement::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            CamfElement::U32 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            CamfElement::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        }
    }
}

/// One dimension of a matrix, outermost first.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CamfDim<'a> {
    pub size: u32,
    /// The dimension's name (often empty).
    pub name: &'a str,
    /// The dimension's index word as stored.
    pub index: u32,
}

/// A matrix entry: its element encoding, dimensions and data bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CamfMatrix<'a> {
    pub element: CamfElement,
    pub dims: Vec<CamfDim<'a>>,
    /// The elements, row-major, little-endian.
    pub data: &'a [u8],
}

macro_rules! typed {
    ($(#[$doc:meta])* $name:ident, $ty:ty, $element:ident) => {
        $(#[$doc])*
        pub fn $name(&self) -> Option<impl ExactSizeIterator<Item = $ty> + '_> {
            (self.element == CamfElement::$element).then(|| {
                self.data
                    .chunks_exact(std::mem::size_of::<$ty>())
                    .map(|c| <$ty>::from_le_bytes(c.try_into().expect("exact chunk")))
            })
        }
    };
}

impl CamfMatrix<'_> {
    /// Number of elements.
    pub fn len(&self) -> usize {
        self.data.len() / self.element.size()
    }

    /// Whether there are no elements.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The dimension sizes, outermost first.
    pub fn shape(&self) -> Vec<u32> {
        self.dims.iter().map(|d| d.size).collect()
    }

    typed!(
        /// The elements when they are stored as `i16`.
        as_i16, i16, I16
    );
    typed!(
        /// The elements when they are stored as `i32`.
        as_i32, i32, I32
    );
    typed!(
        /// The elements when they are stored as `u32`.
        as_u32, u32, U32
    );
    typed!(
        /// The elements when they are stored as `f32`.
        as_f32, f32, F32
    );
    typed!(
        /// The elements when they are stored as `u8`.
        as_u8, u8, U8
    );
    typed!(
        /// The elements when they are stored as `u16`.
        as_u16, u16, U16
    );

    /// Every element converted to `f64` (exact for all encodings).
    pub fn to_f64(&self) -> Vec<f64> {
        self.data.chunks_exact(self.element.size()).map(|c| self.element.to_f64(c)).collect()
    }
}

/// The decoded value of an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CamfValue<'a> {
    /// The text without its terminator (bytes: not every block is valid UTF-8).
    Text(&'a [u8]),
    /// `(key, value)` pairs in order.
    Properties(Vec<(&'a str, &'a str)>),
    Matrix(CamfMatrix<'a>),
    /// A `CMbB` value, or a matrix of an element type not known.
    Binary(&'a [u8]),
    /// An entry of an unknown kind.
    Unknown(&'a [u8]),
}

/// The complete CAMF block of a file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CamfDocument {
    /// The block's coding: 2 (scrambled), 4 or 5 (difference-coded).
    pub compression: u32,
    /// The section's version word.
    pub version: u32,
    /// The four words of the section header after the coding; their meaning depends on it.
    pub header: [u32; 4],
    /// The whole decompressed block.
    pub data: Arc<[u8]>,
    /// The entries in order.
    pub entries: Vec<CamfEntry>,
    /// What was repaired or left out (empty for an intact block; strict decoding fails
    /// instead).
    pub warnings: Vec<String>,
    names: HashMap<String, usize>,
}

fn le32(d: &[u8], o: usize) -> Option<u32> {
    let b = d.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn cstr(d: &[u8], o: usize) -> Option<&str> {
    let s = d.get(o..)?;
    let end = s.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&s[..end]).ok()
}

/// The header of the entry at `at`: `(kind, version, size, name offset, value offset)`,
/// `None` when no entry can start there or its sizes do not fit.
pub(super) fn entry_header(data: &[u8], at: usize) -> Option<(CamfKind, u32, usize, usize, usize)> {
    let h = data.get(at..at.checked_add(20)?)?;
    if &h[..2] != b"CM" {
        return None;
    }
    let kind = match &h[..4] {
        b"CMbT" => CamfKind::Text,
        b"CMbP" => CamfKind::Properties,
        b"CMbM" => CamfKind::Matrix,
        b"CMbB" => CamfKind::Binary,
        other => CamfKind::Unknown([other[0], other[1], other[2], other[3]]),
    };
    let (version, size) = (le32(h, 4)?, le32(h, 8)? as usize);
    let (name, value) = (le32(h, 12)? as usize, le32(h, 16)? as usize);
    (size >= 20 && name < size && value <= size && at.checked_add(size)? <= data.len())
        .then_some((kind, version, size, name, value))
}

/// The matrix of the entry `e` whose value starts at `v`.
pub(super) fn matrix_in(e: &[u8], v: usize) -> Option<std::result::Result<CamfMatrix<'_>, &[u8]>> {
    let (code, ndim, off) = (le32(e, v)?, le32(e, v + 4)? as usize, le32(e, v + 8)? as usize);
    if ndim == 0 || ndim > MAX_DIMENSIONS {
        return None;
    }
    let mut dims = Vec::with_capacity(ndim);
    let mut count = 1usize;
    for i in 0..ndim {
        let at = v.checked_add(12 + 12 * i)?;
        let (size, name, index) = (le32(e, at)?, le32(e, at + 4)? as usize, le32(e, at + 8)?);
        count = count.checked_mul(size as usize)?;
        dims.push(CamfDim { size, name: cstr(e, name).unwrap_or(""), index });
    }
    let Some(element) = CamfElement::from_code(code) else {
        return Some(Err(e.get(off..)?));
    };
    let data = e.get(off..off.checked_add(count.checked_mul(element.size())?)?)?;
    Some(Ok(CamfMatrix { element, dims, data }))
}

/// `(key offset, value offset)` pairs of the property list of entry `e` (value at `v`).
pub(super) fn property_offsets(e: &[u8], v: usize) -> Option<impl Iterator<Item = Option<(usize, usize)>> + '_> {
    let n = le32(e, v)? as usize;
    let area = le32(e, v + 4)? as usize;
    // Every pair takes eight bytes of the entry.
    (n <= e.len() / 8).then_some(())?;
    Some((0..n).map(move |i| {
        let k = area.checked_add(le32(e, v + 8 + 8 * i)? as usize)?;
        let val = area.checked_add(le32(e, v + 12 + 8 * i)? as usize)?;
        Some((k, val))
    }))
}

impl CamfDocument {
    /// Parse a decompressed block. With `strict`, fail on the first bytes that are not an
    /// entry (other than a zero tail) and on entries whose value does not parse; without,
    /// keep what parses and record why in [`CamfDocument::warnings`].
    pub fn parse(data: Vec<u8>, compression: u32, version: u32, header: [u32; 4], strict: bool) -> Result<Self> {
        let mut entries: Vec<CamfEntry> = Vec::new();
        let mut warnings = Vec::new();
        let mut at = 0;
        while at < data.len() && entries.len() < MAX_ENTRIES {
            let Some((kind, entry_version, size, name, value)) = entry_header(&data, at) else {
                // Zero padding to the end is not damage.
                if data[at..].iter().any(|&b| b != 0) {
                    warnings.push(format!("no entry at byte {at} of {}; the rest is not parsed", data.len()));
                }
                break;
            };
            let range = at..at + size;
            let name = match cstr(&data[range.clone()], name) {
                Some(n) => n.to_string(),
                None => {
                    warnings.push(format!("the entry at byte {at} has no readable name"));
                    String::new()
                }
            };
            entries.push(CamfEntry { kind, version: entry_version, name, range, value: at + value..at + size });
            at += size;
        }
        if entries.len() == MAX_ENTRIES {
            warnings.push(format!("more than {MAX_ENTRIES} entries"));
        }
        let data: Arc<[u8]> = data.into();
        let mut names = HashMap::with_capacity(entries.len());
        for (i, e) in entries.iter().enumerate() {
            names.entry(e.name.clone()).or_insert(i);
        }
        let mut doc = CamfDocument { compression, version, header, data, entries, warnings, names };
        let bad: Vec<String> = doc
            .entries
            .iter()
            .filter(|e| doc.value(e).is_none())
            .map(|e| format!("the {} entry \"{}\" does not parse", e.kind.name(), e.name))
            .collect();
        doc.warnings.extend(bad);
        if strict && !doc.warnings.is_empty() {
            return Err(Error::corrupt(format!("X3F CAMF: {}", doc.warnings.join("; "))));
        }
        Ok(doc)
    }

    /// Decompress the `SECc` section of a file and parse it.
    pub(super) fn from_section(section: &[u8], complete: bool, strict: bool) -> Result<Self> {
        let mut stream = CamfStream::new(section)?;
        let (compression, version, header) = stream.header();
        if stream.size() > MAX_BLOCK {
            return Err(Error::LimitExceeded(format!("X3F CAMF block of {} bytes", stream.size())));
        }
        let mut warnings = Vec::new();
        if !complete {
            warnings.push("the CAMF section runs past the end of the file".to_string());
        }
        if let Err(e) = stream.fill(usize::MAX) {
            warnings.push(format!("decompression stopped after {} bytes: {e}", stream.decoded().len()));
        }
        if stream.padded() > 1 {
            warnings.push(format!("the coded data ends {} bytes before the declared size", stream.padded()));
        }
        if strict && !warnings.is_empty() {
            return Err(Error::corrupt(format!("X3F CAMF: {}", warnings.join("; "))));
        }
        // Bytes that were not decoded are left out rather than made up.
        let data = stream.into_decoded();
        let mut doc = Self::parse(data, compression, version, header, strict)?;
        doc.warnings.splice(0..0, warnings);
        Ok(doc)
    }

    /// The first entry called `name`.
    pub fn entry(&self, name: &str) -> Option<&CamfEntry> {
        self.names.get(name).map(|&i| &self.entries[i])
    }

    /// The bytes of an entry (header, name and value).
    pub fn bytes(&self, e: &CamfEntry) -> &[u8] {
        self.data.get(e.range.clone()).unwrap_or(&[])
    }

    /// The typed value of an entry; `None` when it does not parse.
    pub fn value(&self, e: &CamfEntry) -> Option<CamfValue<'_>> {
        let bytes = self.data.get(e.range.clone())?;
        let v = e.value.start.checked_sub(e.range.start)?;
        let tail = bytes.get(v..)?;
        Some(match e.kind {
            CamfKind::Text => {
                let n = le32(bytes, v)? as usize;
                let text = bytes.get(v + 4..v.checked_add(4)?.checked_add(n)?)?;
                CamfValue::Text(text.split(|&b| b == 0).next().unwrap_or(&[]))
            }
            CamfKind::Properties => {
                let pairs = property_offsets(bytes, v)?
                    .map(|p| p.and_then(|(k, val)| Some((cstr(bytes, k)?, cstr(bytes, val)?))))
                    .collect::<Option<Vec<_>>>()?;
                CamfValue::Properties(pairs)
            }
            CamfKind::Matrix => match matrix_in(bytes, v)? {
                Ok(m) => CamfValue::Matrix(m),
                Err(raw) => CamfValue::Binary(raw),
            },
            CamfKind::Binary => CamfValue::Binary(tail),
            CamfKind::Unknown(_) => CamfValue::Unknown(tail),
        })
    }

    /// The matrix called `name`.
    pub fn matrix(&self, name: &str) -> Option<CamfMatrix<'_>> {
        match self.value(self.entry(name)?)? {
            CamfValue::Matrix(m) => Some(m),
            _ => None,
        }
    }

    /// The property list called `name`.
    pub fn properties(&self, name: &str) -> Option<Vec<(&str, &str)>> {
        match self.value(self.entry(name)?)? {
            CamfValue::Properties(p) => Some(p),
            _ => None,
        }
    }

    /// The text called `name`.
    pub fn text(&self, name: &str) -> Option<&[u8]> {
        match self.value(self.entry(name)?)? {
            CamfValue::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// The CAMF document of an X3F file: its first complete calibration section, else the first
/// one (not with `strict`). `Ok(None)` when the file has none.
pub fn camf_document(data: &[u8], strict: bool) -> Result<Option<CamfDocument>> {
    if !super::probe(data) {
        return Ok(None);
    }
    let container = Container::parse(data)?;
    let section = container.calibration.iter().find(|s| s.is_complete(data)).or(container.calibration.first());
    section.map(|s| CamfDocument::from_section(s.available(data), s.is_complete(data), strict)).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sigma::camf::tests::Block;

    fn parse(data: Vec<u8>, strict: bool) -> Result<CamfDocument> {
        CamfDocument::parse(data, 2, 0x20000, [0; 4], strict)
    }

    /// An entry of kind `kind` with a raw value.
    fn raw_entry(kind: &[u8; 4], name: &str, value: &[u8]) -> Vec<u8> {
        let mut e = kind.to_vec();
        let name_off = 20;
        let value_off = (name_off + name.len() + 1).div_ceil(4) * 4;
        let size = value_off + value.len();
        for v in [0x20000, size as u32, name_off as u32, value_off as u32] {
            e.extend(v.to_le_bytes());
        }
        e.extend(name.as_bytes());
        e.resize(value_off, 0);
        e.extend(value);
        e
    }

    /// A matrix entry of element code `code` with the given dimensions and data.
    fn matrix_entry(name: &str, code: u32, dims: &[u32], data: &[u8]) -> Vec<u8> {
        let value_off = (20 + name.len() + 1).div_ceil(4) * 4;
        let data_off = value_off + 12 + 12 * dims.len();
        let mut v = Vec::new();
        for x in [code, dims.len() as u32, data_off as u32] {
            v.extend(x.to_le_bytes());
        }
        for (i, d) in dims.iter().enumerate() {
            for x in [*d, 0, i as u32] {
                v.extend(x.to_le_bytes());
            }
        }
        v.extend(data);
        raw_entry(b"CMbM", name, &v)
    }

    #[test]
    fn every_kind_and_encoding_keeps_its_bytes() {
        let mut b = Block::default().text("Title", "hello").property("P", &[("a", "1"), ("b", "")]).0;
        b.extend(matrix_entry("I16", 0, &[2], &[0xff, 0xff, 2, 0]));
        b.extend(matrix_entry("I32", 1, &[1], &(-5i32).to_le_bytes()));
        b.extend(matrix_entry("U32", 2, &[1], &3_600_000_000u32.to_le_bytes()));
        b.extend(matrix_entry("U8", 5, &[1, 1, 1, 1, 1, 1, 1, 2], &[7, 8]));
        b.extend(matrix_entry("U16", 6, &[1], &[1, 1]));
        b.extend(matrix_entry("Odd", 9, &[1], &[1, 2, 3]));
        b.extend(raw_entry(b"CMbB", "Blob", &[9, 8, 7]));
        b.extend(raw_entry(b"CMbZ", "Future", &[4, 5]));
        b.extend(matrix_entry("After", 5, &[1], &[3]));
        b.extend([0; 40]);
        let doc = parse(b.clone(), true).unwrap();
        assert_eq!((doc.entries.len(), doc.data.len()), (11, b.len()));
        assert_eq!(&doc.data[..], &b[..]);
        assert_eq!(doc.text("Title"), Some(&b"hello"[..]));
        assert_eq!(doc.properties("P"), Some(vec![("a", "1"), ("b", "")]));
        assert_eq!(doc.matrix("I16").unwrap().as_i16().unwrap().collect::<Vec<_>>(), [-1, 2]);
        assert_eq!(doc.matrix("I32").unwrap().as_i32().unwrap().next(), Some(-5));
        assert_eq!(doc.matrix("U32").unwrap().to_f64(), [3_600_000_000.0]);
        let m = doc.matrix("U8").unwrap();
        assert_eq!((m.shape().len(), m.len(), m.as_i16().is_none()), (8, 2, true));
        assert_eq!(doc.matrix("U16").unwrap().as_u16().unwrap().next(), Some(257));
        let odd = doc.entry("Odd").unwrap();
        assert_eq!(doc.value(odd), Some(CamfValue::Binary(&[1, 2, 3])));
        assert_eq!(doc.value(doc.entry("Blob").unwrap()), Some(CamfValue::Binary(&[9, 8, 7])));
        let future = doc.entry("Future").unwrap();
        assert_eq!(future.kind, CamfKind::Unknown(*b"CMbZ"));
        assert_eq!(doc.value(future), Some(CamfValue::Unknown(&[4, 5])));
        assert_eq!(doc.matrix("After").unwrap().to_f64(), [3.0]);
    }

    #[test]
    fn damage_is_reported_or_refused() {
        let good = Block::default().matrix("A", &[2], &[1.0, 2.0]).0;
        // Garbage after the first entry; a truncated second entry.
        for tail in [&b"nonsense"[..], &good[..30]] {
            let mut b = good.clone();
            b.extend(tail);
            assert!(parse(b.clone(), true).is_err());
            let doc = parse(b, false).unwrap();
            assert_eq!((doc.entries.len(), doc.warnings.len()), (1, 1), "{:?}", doc.warnings);
        }
        // Dimensions that overflow or exceed the entry, and more than eight of them.
        for dims in [&[1u32 << 31, 1 << 31, 4][..], &[100], &[1; 9]] {
            let doc = parse(matrix_entry("M", 3, dims, &[0; 8]), false).unwrap();
            assert!(doc.matrix("M").is_none() && doc.warnings.len() == 1, "{dims:?}");
            assert!(parse(matrix_entry("M", 3, dims, &[0; 8]), true).is_err());
        }
        // A property list that claims more pairs than it has room for.
        let mut v = u32::MAX.to_le_bytes().to_vec();
        v.extend(0u32.to_le_bytes());
        let doc = parse(raw_entry(b"CMbP", "P", &v), false).unwrap();
        assert!(doc.properties("P").is_none());
        // Cut anywhere, nothing panics.
        for cut in 0..good.len() {
            let doc = parse(good[..cut].to_vec(), false).unwrap();
            assert!(doc.matrix("A").is_none());
        }
    }
}
