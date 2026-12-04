//! Helpers shared by format decoders: camera-database application, TIFF payload
//! access, preview discovery, and a generic decoder implementation for formats whose
//! payload is fully described by a closure.

use flashraw_camera_db::Camera;
use flashraw_core::tiff::{Ifd, Tiff, tags};
use flashraw_core::*;

/// Options for opening a file.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct OpenOptions {
    pub limits: Limits,
    /// X3F only: how much of the CAMF calibration block to read.
    pub camf: crate::sigma::CamfMode,
    /// X3F only: with [`crate::sigma::CamfMode::Full`], and for the CAMF document asked of an
    /// opened file, fail on a damaged block instead of keeping what parses with warnings.
    pub strict_camf: bool,
}

impl OpenOptions {
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_camf(mut self, camf: crate::sigma::CamfMode) -> Self {
        self.camf = camf;
        self
    }

    pub fn with_strict_camf(mut self, strict: bool) -> Self {
        self.strict_camf = strict;
        self
    }
}

/// Look up the camera database for the file's make/model and decoder mode, and fill
/// canonical names into `meta`.
pub fn db_lookup(meta: &mut RawMetadata, mode: &str) -> Option<&'static Camera> {
    let cam = flashraw_camera_db::find(&meta.make, &meta.model, mode).or_else(|| {
        // Some files pad/abbreviate the make; retry with the model alone under the canonical make.
        flashraw_camera_db::find_any(&meta.make, &meta.model)
    });
    if let Some(c) = cam {
        meta.canonical_make = c.canonical_make.to_string();
        meta.canonical_model = c.canonical_model_for(&meta.model).to_string();
    } else {
        if meta.canonical_make.is_empty() {
            meta.canonical_make = flashraw_camera_db::canonical_make(&meta.make).to_string();
            if meta.canonical_make.is_empty() {
                meta.canonical_make = meta.make.clone();
            }
        }
        if meta.canonical_model.is_empty() {
            meta.canonical_model = tidy_model(&strip_make_prefix(&meta.model, &meta.canonical_make));
        }
    }
    if !mode.is_empty() {
        meta.set_extra("mode", mode);
    }
    cam
}

/// "NIKON D850" → "D850" when the make is Nikon, etc. The make must end at a word
/// boundary: whitespace, or a hyphen/underscore followed by a letter ("LG-H815" → "H815",
/// "SAMSUNG-SM-G930A" → "SM-G930A"; "OM-1" keeps its make-like prefix, "LGE" never
/// matches "LG-...").
pub fn strip_make_prefix(model: &str, make: &str) -> String {
    let m = model.trim();
    for prefix in [make, make.split_whitespace().next().unwrap_or(make)] {
        let (Some(head), Some(rest)) = (m.get(..prefix.len()), m.get(prefix.len()..)) else { continue };
        if prefix.is_empty() || rest.is_empty() || !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let mut chars = rest.chars();
        let boundary = match chars.next() {
            Some(c) if c.is_whitespace() => true,
            Some('-' | '_') => chars.next().is_some_and(|c| c.is_ascii_alphabetic()),
            _ => false,
        };
        if boundary {
            let rest = rest.trim_start();
            return rest.strip_prefix(['-', '_']).unwrap_or(rest).trim().to_string();
        }
    }
    m.to_string()
}

/// Model name for display when the camera database has no entry: whitespace runs
/// collapsed and a trailing firmware signature ("DCS460B         FILE VERSION 3") cut.
pub fn tidy_model(model: &str) -> String {
    let words: Vec<&str> = model.split_whitespace().collect();
    let n = words.len();
    let keep = if n >= 3
        && words[n - 3] == "FILE"
        && words[n - 2] == "VERSION"
        && words[n - 1].bytes().all(|b| b.is_ascii_digit())
    {
        n - 3
    } else {
        n
    };
    if keep == 0 { words.join(" ") } else { words[..keep].join(" ") }
}

/// Which `FrameInfo` fields the file itself already provided (the database only fills gaps).
#[derive(Debug, Clone, Copy, Default)]
pub struct Known {
    pub cfa: bool,
    pub crop: bool,
    pub active_area: bool,
    pub black: bool,
    pub white: bool,
    pub color: bool,
    pub masked: bool,
}

/// Apply camera-database knowledge to `info` for fields not marked as `known`.
pub fn apply_db(info: &mut FrameInfo, meta: &RawMetadata, cam: Option<&'static Camera>, known: Known) {
    if let Some(c) = cam {
        if !known.cfa {
            if let Some(p) = c.cfa.and_then(parse_db_cfa) {
                info.cfa = Some(p);
                info.layout = layout_for(&p);
            }
        }
        if !known.crop || !known.active_area {
            if let Some((x, y, w, h)) = c.resolve_crop(info.width, info.height) {
                let r = Rect::new(x, y, w, h);
                if !known.crop {
                    info.crop = r;
                }
                if !known.active_area {
                    info.active_area = r;
                }
            }
        }
        if !known.masked && info.masked_areas.is_empty() {
            for &[x, w] in c.black_areas_v {
                info.masked_areas.push(Rect::new(x, 0, w, info.height));
            }
            for &[y, h] in c.black_areas_h {
                info.masked_areas.push(Rect::new(0, y, info.width, h));
            }
        }
        let iso = meta.exposure.iso.unwrap_or(0);
        let row = c.sensor(iso);
        if !known.black {
            match row {
                Some(s) if s.black_colors.len() >= 4 => {
                    info.black_level = BlackLevel::pattern2x2([
                        s.black_colors[0] as f32,
                        s.black_colors[1] as f32,
                        s.black_colors[2] as f32,
                        s.black_colors[3] as f32,
                    ]);
                }
                Some(s) if s.black >= 0 => info.black_level = BlackLevel::uniform(s.black as f32),
                // No black level in the database (no sensor row, or a negative black): measure it
                // from the optical-black areas when the frame has some and the decoder set none.
                _ => {
                    if !info.masked_areas.is_empty() && info.black_level.values.iter().all(|&v| v == 0.0) {
                        info.black_from_masked = true;
                    }
                }
            }
        }
        if let Some(s) = row.filter(|s| !known.white && s.white > 0) {
            info.white_level = WhiteLevel::uniform(s.white as u32);
        }
    }
    if !known.color && info.color_matrices.color.is_empty() {
        info.color_matrices = db_color(meta, cam);
    }
}

/// Colour matrix from the database (exact entry first, fallback colour table second).
pub fn db_color(meta: &RawMetadata, cam: Option<&'static Camera>) -> ColorMatrices {
    let m: Option<&[i32]> = cam.map(|c| c.color_matrix).filter(|m| !m.is_empty()).or_else(|| {
        flashraw_camera_db::find_matrix(&meta.canonical_make, &meta.canonical_model).map(|m| m.color_matrix)
    });
    let mut out = ColorMatrices::default();
    if let Some(m) = m {
        let rows = m.len() / 3;
        if let Some(cm) = ColorMatrix::new(Illuminant::D65, rows, m.iter().map(|&v| v as f32 / 10000.0).collect()) {
            out.color.push(cm);
            out.source = ColorSource::CameraDb;
        }
    }
    out
}

pub fn parse_db_cfa(s: &str) -> Option<CfaPattern> {
    let rows: Vec<&str> = s.split('/').collect();
    if rows.len() > 1 { CfaPattern::parse_dims(s, rows[0].len(), rows.len()) } else { CfaPattern::parse(s) }
}

pub fn layout_for(p: &CfaPattern) -> SensorLayout {
    if p.is_bayer() {
        SensorLayout::Bayer
    } else if p.is_xtrans() {
        SensorLayout::XTrans
    } else if p.width() == 4 && p.height() == 4 && {
        let c = p.colors();
        c[0] == c[1] && c[0] == c[4] && c[0] == c[5]
    } {
        SensorLayout::QuadBayer
    } else {
        SensorLayout::OtherCfa
    }
}

/// TIFF-EP / EXIF CFA pattern (0x828D/0x828E or 0xA302) from an IFD.
pub fn tiff_ep_cfa(ifd: &Ifd) -> Option<CfaPattern> {
    if let (Some(dim), Some(pat)) = (ifd.get(tags::CFA_REPEAT_PATTERN_DIM), ifd.get(tags::CFA_PATTERN_EP)) {
        let (h, w) = (dim.u32(0)? as usize, dim.u32(1)? as usize);
        let cols: Option<Vec<CfaColor>> = pat.bytes().iter().take(w * h).map(|&b| CfaColor::from_dng(b)).collect();
        return CfaPattern::new(w, h, &cols?);
    }
    if let Some(p) = ifd.get(tags::CFA_PATTERN) {
        // EXIF CFAPattern: u16 width, u16 height (byte order ambiguous), then colours.
        let b = p.bytes();
        if b.len() >= 8 {
            let (mut w, mut h) = (u16::from_le_bytes([b[0], b[1]]) as usize, u16::from_le_bytes([b[2], b[3]]) as usize);
            if w > 8 || h > 8 {
                w = u16::from_be_bytes([b[0], b[1]]) as usize;
                h = u16::from_be_bytes([b[2], b[3]]) as usize;
            }
            let cols: Option<Vec<CfaColor>> = b.get(4..4 + w * h)?.iter().map(|&c| CfaColor::from_dng(c)).collect();
            return CfaPattern::new(w, h, &cols?);
        }
    }
    None
}

/// `(offset, length)` pairs of an IFD's strips.
pub fn strips(ifd: &Ifd) -> Vec<(usize, usize)> {
    let offs = ifd.get(tags::STRIP_OFFSETS).map(|e| e.u32s()).unwrap_or_default();
    let lens = ifd.get(tags::STRIP_BYTE_COUNTS).map(|e| e.u32s()).unwrap_or_default();
    offs.iter().zip(lens.iter().chain(std::iter::repeat(&0))).map(|(&o, &l)| (o as usize, l as usize)).collect()
}

/// True when `ifd` describes a preview or thumbnail rather than sensor data: a
/// reduced-resolution image (NewSubFileType bit 0) or an 8-bit RGB / YCbCr image.
/// Raw IFD selection must never fall back to such an image, whatever data is present.
pub fn is_preview_ifd(ifd: &Ifd) -> bool {
    ifd.is_reduced_resolution() || (ifd.bps() <= 8 && matches!(ifd.u32(tags::PHOTOMETRIC), Some(2 | 6)))
}

/// Offset of the first IFD the TIFF structure points to but the file does not fully
/// contain (a SubIFD, EXIF or next-IFD pointer past the end, or a directory whose
/// entries run past it): the mark of a truncated file.
pub fn unreadable_ifd(tiff: &Tiff) -> Option<u64> {
    let data = tiff.data;
    let incomplete = |o: u32| -> bool {
        let o = o as usize;
        match data.get(o..o.saturating_add(2)) {
            Some(n) => o + 2 + tiff.order.u16([n[0], n[1]]) as usize * 12 > data.len(),
            None => true,
        }
    };
    for ifd in tiff.all_ifds() {
        if incomplete(ifd.offset) {
            return Some(ifd.offset as u64);
        }
        let mut pointers: Vec<u32> = ifd.get(tags::SUB_IFDS).map(|e| e.u32s()).unwrap_or_default();
        pointers.extend(ifd.u32(tags::EXIF_IFD));
        pointers.extend((ifd.next != 0).then_some(ifd.next));
        if let Some(&o) = pointers.iter().find(|&&o| incomplete(o)) {
            return Some(o as u64);
        }
        // A SubIFDs array cut short by the end of the file.
        if let Some(e) = ifd.get(tags::SUB_IFDS) {
            if (e.data.len() as u64) < e.count as u64 * 4 {
                return Some(e.value_pos as u64);
            }
        }
    }
    None
}

/// The error for a TIFF-based file without a usable raw image IFD: a [`Error::CorruptFile`]
/// when the file is truncated inside its IFD structure (the raw IFD is then missing; `format`
/// names the format), otherwise `otherwise`.
pub fn no_raw_ifd(tiff: &Tiff, format: &str, otherwise: Error) -> Error {
    match unreadable_ifd(tiff) {
        Some(o) => Error::corrupt_at(
            format!(
                "{format}: truncated file, the image directory at offset {o} lies past the end of the data ({} bytes); \
                 the raw image is missing",
                tiff.data.len()
            ),
            o,
        ),
        None => otherwise,
    }
}

/// `(offset, length)` pairs of an IFD's tiles.
pub fn tiles(ifd: &Ifd) -> Vec<(usize, usize)> {
    let offs = ifd.get(tags::TILE_OFFSETS).map(|e| e.u32s()).unwrap_or_default();
    let lens = ifd.get(tags::TILE_BYTE_COUNTS).map(|e| e.u32s()).unwrap_or_default();
    offs.iter().zip(lens.iter().chain(std::iter::repeat(&0))).map(|(&o, &l)| (o as usize, l as usize)).collect()
}

/// An IFD's payload as one byte range (strips are contiguous in the common case): from
/// the first strip offset to the end of the last strip. Resolved leniently when the file
/// is opened; decoders check the bytes they need with [`PayloadRange::require`] or
/// [`PayloadRange::rows`], so a truncated payload fails (or is recovered) when it is
/// decoded, not when the file is parsed.
#[derive(Debug, Clone, Copy)]
pub struct PayloadRange<'a> {
    /// File offset of the first strip.
    pub offset: usize,
    /// Declared length (to the end of the last strip; to the end of the file when the
    /// strips declare no length).
    pub declared: usize,
    /// The declared range as far as the file holds it (empty when `offset` is past EOF).
    pub bytes: &'a [u8],
    /// `Strip(0)` for a single strip, [`DataUnit::Payload`] for several.
    pub unit: DataUnit,
}

impl<'a> PayloadRange<'a> {
    /// The first `needed` bytes of the payload in `data` (the whole file), under the
    /// context's corruption policy (see [`DecodeContext::sensor_bytes`]). The geometry
    /// decides what is needed: a declared length beyond it may run past the end of the
    /// file, and one short of it is read on when the file holds the bytes.
    pub fn require(&self, data: &'a [u8], ctx: &DecodeContext, needed: usize) -> Result<SensorBytes<'a>> {
        ctx.sensor_bytes(data, self.unit, self.offset, needed)
    }

    /// [`PayloadRange::require`] for rows; a recovered truncation is reported with the
    /// samples the available bytes do not cover.
    pub fn rows(&self, data: &'a [u8], ctx: &DecodeContext, geometry: RowGeometry) -> Result<&'a [u8]> {
        ctx.sensor_rows(data, self.unit, self.offset, geometry)
    }
}

/// The payload range of an IFD's strips (see [`PayloadRange`]). Fails only when the
/// IFD has no strip offsets.
pub fn contiguous_payload<'a>(data: &'a [u8], ifd: &Ifd) -> Result<PayloadRange<'a>> {
    let s = strips(ifd);
    let (first, _) = *s.first().ok_or_else(|| Error::invalid_metadata("image without strip offsets"))?;
    let end = s.iter().map(|&(o, l)| o.saturating_add(l)).max().unwrap_or(first);
    let declared = if end <= first { data.len().saturating_sub(first) } else { end - first };
    let start = first.min(data.len());
    let stop = first.saturating_add(declared).min(data.len()).max(start);
    let unit = if s.len() == 1 { DataUnit::Strip(0) } else { DataUnit::Payload };
    Ok(PayloadRange { offset: first, declared, bytes: &data[start..stop], unit })
}

/// Decode a compressed strip or tile (`(offset, length)` in `data`) under the context's
/// corruption policy. Strict: a range past the end of the file fails with a structured
/// truncation before decoding. Recover: `decode` runs on the bytes present; a unit that
/// is truncated or fails with [`Error::CorruptFile`] is zero-filled (`clear`) and
/// reported with its `samples`; a truncated unit whose stream still decodes is reported
/// with none filled.
pub fn compressed_unit(
    data: &[u8],
    ctx: &DecodeContext,
    unit: DataUnit,
    (offset, len): (usize, usize),
    samples: u64,
    decode: impl FnOnce(&[u8]) -> Result<()>,
    clear: impl FnOnce(),
) -> Result<()> {
    let src = ctx.sensor_bytes(data, unit, offset, len)?;
    let res = decode(src.bytes);
    let reason = match (res, src.truncation) {
        (Ok(()), None) => return Ok(()),
        (Ok(()), Some(t)) => {
            ctx.recovered(CorruptReason::Truncated(t), 0);
            return Ok(());
        }
        (Err(e), _) if !matches!(e, Error::CorruptFile { .. }) => return Err(e),
        (Err(_), Some(t)) => CorruptReason::Truncated(t),
        (Err(e), None) if ctx.recover => CorruptReason::InvalidUnit { unit, message: e.to_string() },
        (Err(e), None) => return Err(e),
    };
    clear();
    ctx.recovered(reason, samples);
    Ok(())
}

/// Discover embedded JPEG / RGB previews in a TIFF structure.
pub fn tiff_previews(data: &[u8], base: usize, tiff: &Tiff, orientation: Orientation) -> Vec<PreviewInfo> {
    let mut out = Vec::new();
    for ifd in tiff.all_ifds() {
        // JPEGInterchangeFormat thumbnails.
        if let (Some(o), Some(l)) =
            (ifd.u32(tags::JPEG_INTERCHANGE_FORMAT), ifd.u32(tags::JPEG_INTERCHANGE_FORMAT_LENGTH))
        {
            push_jpeg(data, base + o as usize, l as usize, orientation, &mut out);
            continue;
        }
        let comp = ifd.compression();
        let photometric = ifd.u32(tags::PHOTOMETRIC).unwrap_or(0);
        let s = strips(ifd);
        if s.len() == 1 && (comp == 6 || comp == 7 || comp == 99) && photometric != 32803 && photometric != 34892 {
            let (o, l) = s[0];
            push_jpeg(data, base + o, l, orientation, &mut out);
        } else if comp == 1
            && photometric == 2
            && ifd.bps() == 8
            && ifd.u32(tags::SAMPLES_PER_PIXEL) == Some(3)
            && s.len() == 1
        {
            let (o, l) = s[0];
            let (w, h) = (ifd.width(), ifd.height());
            let need = (w as u64) * (h as u64) * 3;
            let end = base.checked_add(o).and_then(|v| v.checked_add(l));
            if w > 0 && h > 0 && (l as u64) >= need && end.is_some_and(|e| e <= data.len()) {
                out.push(PreviewInfo::new(
                    (base + o) as u64,
                    need,
                    w,
                    h,
                    PreviewEncoding::Rgb8,
                    orientation,
                    PreviewKind::Thumbnail,
                ));
            }
        }
    }
    classify_previews(&mut out);
    out
}

/// Add a JPEG preview if the range is valid and starts with SOI.
pub fn push_jpeg(data: &[u8], offset: usize, len: usize, orientation: Orientation, out: &mut Vec<PreviewInfo>) {
    if len < 4 || offset.checked_add(len).is_none_or(|e| e > data.len()) {
        return;
    }
    let d = &data[offset..offset + len];
    if d[0] != 0xFF || d[1] != 0xD8 {
        return;
    }
    if out.iter().any(|p| p.offset == offset as u64) {
        return;
    }
    let (w, h) = flashraw_codecs::jpeg::dimensions(d).unwrap_or((0, 0));
    out.push(PreviewInfo::new(
        offset as u64,
        len as u64,
        w,
        h,
        PreviewEncoding::Jpeg,
        orientation,
        PreviewKind::Preview,
    ));
}

/// Label previews: the smallest is the thumbnail; previews >= 1/2 of the largest dimension are "full size".
pub fn classify_previews(p: &mut [PreviewInfo]) {
    if p.is_empty() {
        return;
    }
    let max = p.iter().map(|x| x.width.max(x.height)).max().unwrap_or(0);
    let min_area = p.iter().map(|x| x.width as u64 * x.height as u64).min().unwrap_or(0);
    for x in p.iter_mut() {
        x.kind = if p_len_area(x) == min_area && x.width.max(x.height) <= 640 {
            PreviewKind::Thumbnail
        } else if x.width.max(x.height) >= 1600 && x.width.max(x.height) * 2 >= max {
            PreviewKind::FullSize
        } else {
            PreviewKind::Preview
        };
    }
}

fn p_len_area(x: &PreviewInfo) -> u64 {
    x.width as u64 * x.height as u64
}

/// `size` (either orientation) as an image size inside a `width x height` active area: it
/// must fit, differ from the area, and span (nearly) the whole area in one direction,
/// the camera's own output being the area minus a few border pixels, or a narrower
/// aspect ratio (1:1, 4:3, 16:9, DX/APS-C) of it.
fn image_size_fit(width: u32, height: u32, size: (u32, u32)) -> Option<(u32, u32)> {
    let ok = |(w, h): (u32, u32)| {
        w > 0
            && h > 0
            && w <= width
            && h <= height
            && (w, h) != (width, height)
            && (w as u64 * 100 >= width as u64 * 97 || h as u64 * 100 >= height as u64 * 97)
            && w as u64 * 2 >= width as u64
            && h as u64 * 2 >= height as u64
    };
    [size, (size.1, size.0)].into_iter().find(|&s| ok(s))
}

/// Move `r` so its origin has the same (even) parity as `within`'s, keeping the CFA phase
/// of the cropped image equal to the active area's; stays inside `within`.
pub fn even_crop_origin(r: Rect, within: Rect) -> Rect {
    let fix = |pos: u32, len: u32, lo: u32, hi: u32| {
        if (pos.wrapping_sub(lo)) % 2 == 0 {
            pos
        } else if pos > lo {
            pos - 1
        } else if pos + 1 + len <= hi {
            pos + 1
        } else {
            pos
        }
    };
    Rect::new(
        fix(r.x, r.width, within.x, within.right()),
        fix(r.y, r.height, within.y, within.bottom()),
        r.width,
        r.height,
    )
}

/// The rectangle of `w x h` centred in `area`, on an even offset from its origin.
pub fn centred_crop(area: Rect, w: u32, h: u32) -> Rect {
    let off = |a: u32, b: u32| (a.saturating_sub(b) / 2) & !1;
    Rect::new(area.x + off(area.width, w), area.y + off(area.height, h), w.min(area.width), h.min(area.height))
}

/// Default crop for formats without a crop field of their own: the camera's image area.
///
/// When the format left `crop` equal to the active area, the image size the camera
/// itself produced decides: the size the file records ([`RawMetadata::image_size`]:
/// EXIF pixel dimensions, vendor maker-note fields), else the embedded full-size JPEG
/// preview. It is placed at the camera database's measured offset for that body and
/// active-area size, or centred. Without a size in the file, the database's measured
/// image area for that active-area size applies. DNG keeps its own DefaultCrop.
pub fn resolve_default_crop(format: RawFormat, meta: &mut RawMetadata, info: &mut FrameInfo) {
    if format == RawFormat::Dng {
        return;
    }
    let aa = info.active_area;
    if info.crop != aa {
        meta.set_extra(EXTRA_CROP_SOURCE, "file");
        return;
    }
    if aa.is_empty() || aa.right() > info.width || aa.bottom() > info.height {
        return;
    }
    let cam = flashraw_camera_db::find(&meta.make, &meta.model, meta.extra("mode").unwrap_or(""))
        .or_else(|| flashraw_camera_db::find_any(&meta.make, &meta.model));
    let preview = meta
        .previews
        .iter()
        .filter(|p| p.encoding == PreviewEncoding::Jpeg && p.kind == PreviewKind::FullSize)
        .max_by_key(|p| p.width as u64 * p.height as u64)
        .map(|p| (p.width, p.height));
    let size = [("image-size", meta.image_size()), ("preview", preview)]
        .into_iter()
        .find_map(|(src, s)| s.and_then(|s| image_size_fit(aa.width, aa.height, s)).map(|s| (src, s)));
    let at = |c: [u32; 4]| Rect::new(aa.x + c[0], aa.y + c[1], c[2], c[3]);
    let (source, crop) = match size {
        Some((src, (w, h))) => {
            let db = cam.and_then(|c| c.image_crop(aa.width, aa.height, Some((w, h))));
            (src, db.map(at).unwrap_or_else(|| centred_crop(aa, w, h)))
        }
        None => match cam.and_then(|c| c.image_crop(aa.width, aa.height, None)) {
            Some(c) => ("camera-db", at(c)),
            None => return,
        },
    };
    if let Some(c) = crop.intersect(&aa).filter(|c| *c == crop && *c != aa) {
        info.crop = c;
        meta.set_extra(EXTRA_CROP_SOURCE, source);
    }
}

/// Fill derived metadata fields from frame info.
pub fn finish_metadata(meta: &mut RawMetadata, info: &FrameInfo, format: RawFormat) {
    meta.format = Some(format);
    meta.compression = Some(info.compression);
    meta.bits_per_sample = info.bits_per_sample;
    meta.raw_width = info.width;
    meta.raw_height = info.height;
    meta.width = info.crop.width;
    meta.height = info.crop.height;
    if info.orientation != Orientation::Normal || meta.orientation == Orientation::Normal {
        meta.orientation = info.orientation;
    }
    // Formats that resolve vendor orientation records fill `orientation_info` themselves;
    // otherwise only the container's standard field is known.
    if meta.orientation_info.resolved != meta.orientation {
        meta.orientation_info = OrientationMetadata::from_container(meta.orientation);
    }
}

type DecodeFn<'a> = dyn Fn(&DecodeContext) -> Result<RawImage> + Send + Sync + 'a;
type RegionFn<'a> = dyn Fn(&DecodeContext, Rect) -> Result<RawImage> + Send + Sync + 'a;

/// A [`RawDecoder`] built from parsed state plus a decode closure. Most formats use
/// this instead of hand-writing the trait.
pub struct SimpleDecoder<'a> {
    pub format: RawFormat,
    pub meta: RawMetadata,
    pub info: FrameInfo,
    pub decode: Box<DecodeFn<'a>>,
    pub region: Option<Box<RegionFn<'a>>>,
    pub random_access: RandomAccess,
    pub units: Vec<DecodeUnit>,
    pub packed: Option<PackedPayload<'a>>,
}

impl<'a> SimpleDecoder<'a> {
    pub fn new(format: RawFormat, mut meta: RawMetadata, mut info: FrameInfo, decode: Box<DecodeFn<'a>>) -> Self {
        info.sanitize();
        resolve_default_crop(format, &mut meta, &mut info);
        finish_metadata(&mut meta, &info, format);
        SimpleDecoder {
            format,
            meta,
            info,
            decode,
            region: None,
            random_access: RandomAccess::Sequential,
            units: Vec::new(),
            packed: None,
        }
    }
}

impl RawDecoder for SimpleDecoder<'_> {
    fn format(&self) -> RawFormat {
        self.format
    }
    fn metadata(&self) -> &RawMetadata {
        &self.meta
    }
    fn frame_info(&self) -> &FrameInfo {
        &self.info
    }
    fn decode(&self, ctx: &DecodeContext) -> Result<RawImage> {
        (self.decode)(ctx)
    }
    fn random_access(&self) -> RandomAccess {
        self.random_access
    }
    fn units(&self) -> Vec<DecodeUnit> {
        self.units.clone()
    }
    fn decode_region(&self, ctx: &DecodeContext, region: Rect) -> Result<RawImage> {
        match &self.region {
            Some(f) => f(ctx, region),
            None => self.decode(ctx)?.crop(region),
        }
    }
    fn packed_payload(&self) -> Option<PackedPayload<'_>> {
        self.packed
    }
}

/// Apply a 16-bit lookup curve in place (parallel when large).
pub fn apply_curve(img: &mut [u16], curve: &[u16], parallel: bool) {
    if curve.is_empty() {
        return;
    }
    let last = *curve.last().unwrap();
    let n = curve.len();
    flashraw_core::par::for_each_row_chunk_bounded(img, 1 << 16, par::memory_bound_workers(), parallel, |_, c| {
        if let Ok(full) = <&[u16; 1 << 16]>::try_from(curve) {
            // Every 16-bit value has an entry: a plain lookup.
            c.iter_mut().for_each(|v| *v = full[usize::from(*v)]);
            return;
        }
        for v in c.iter_mut() {
            let i = *v as usize;
            *v = if i < n { curve[i] } else { last };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_prefix() {
        assert_eq!(strip_make_prefix("NIKON D850", "Nikon"), "D850");
        assert_eq!(strip_make_prefix("Canon EOS R5", "Canon"), "EOS R5");
        assert_eq!(strip_make_prefix("ILCE-7RM5", "Sony"), "ILCE-7RM5");
        assert_eq!(strip_make_prefix("NIKON D1 ", "NIKON"), "D1");
        // Word boundaries only.
        assert_eq!(strip_make_prefix("LG-H815", "LG"), "H815");
        assert_eq!(strip_make_prefix("LG-H815", "LGE"), "LG-H815");
        assert_eq!(strip_make_prefix("SAMSUNG-SM-G930A", "samsung"), "SM-G930A");
        assert_eq!(strip_make_prefix("ASUS_I01WD", "asus"), "I01WD");
        assert_eq!(strip_make_prefix("OM-1", "OM System"), "OM-1");
        assert_eq!(strip_make_prefix("OM-1MarkII", "OM"), "OM-1MarkII");
        assert_eq!(strip_make_prefix("PENTAXK-5", "PENTAX"), "PENTAXK-5");
        assert_eq!(strip_make_prefix("Canon", "Canon"), "Canon");
        assert_eq!(strip_make_prefix("LG-", "LG"), "LG-");
        // Multi-byte text next to the prefix never splits a character.
        assert_eq!(strip_make_prefix("Ünï X", "U"), "Ünï X");
    }

    #[test]
    fn tidy_models() {
        assert_eq!(tidy_model("DCS460B         FILE VERSION 3"), "DCS460B");
        assert_eq!(tidy_model("Kodak Digital Science DC50 Zoom "), "Kodak Digital Science DC50 Zoom");
        assert_eq!(tidy_model(" CFV-50c/Flash Sync"), "CFV-50c/Flash Sync");
        assert_eq!(tidy_model("E-M10 Mark III  "), "E-M10 Mark III");
        assert_eq!(tidy_model("FILE VERSION 3"), "FILE VERSION 3");
        assert_eq!(tidy_model("X FILE VERSION 3b"), "X FILE VERSION 3b");
        assert_eq!(tidy_model(""), "");
    }

    fn camera(sensors: &'static [flashraw_camera_db::SensorInfo]) -> Camera {
        Camera {
            make: "Test",
            model: "Test",
            mode: "",
            canonical_make: "Test",
            canonical_model: "Test",
            aliases: &[],
            cfa: None,
            crop: None,
            black_areas_v: &[[0, 8]],
            black_areas_h: &[],
            sensors,
            color_matrix: &[],
            hints: &[],
            no_size_match: false,
            orientation: None,
            image_crops: &[],
        }
    }

    const fn row(black: i32, white: i32) -> flashraw_camera_db::SensorInfo {
        flashraw_camera_db::SensorInfo { black, white, black_colors: &[], iso_min: 0, iso_max: 0, iso_list: &[] }
    }

    fn levels(cam: Camera, decoder_black: f32, known: Known) -> FrameInfo {
        let cam: &'static Camera = Box::leak(Box::new(cam));
        let mut info = FrameInfo::new(64, 32, 12);
        info.black_level = BlackLevel::uniform(decoder_black);
        info.white_level = WhiteLevel::uniform(4095);
        apply_db(&mut info, &RawMetadata::default(), Some(cam), known);
        info
    }

    #[test]
    fn database_levels_and_their_absence() {
        // A stored level is used when the file states none.
        static STORED: [flashraw_camera_db::SensorInfo; 1] = [row(128, 4000)];
        let i = levels(camera(&STORED), 0.0, Known::default());
        assert_eq!((i.black_level.values[0], i.white_level.values[0], i.black_from_masked), (128.0, 4000, false));
        // The file's own levels win.
        let i = levels(camera(&STORED), 64.0, Known { black: true, white: true, ..Default::default() });
        assert_eq!((i.black_level.values[0], i.white_level.values[0]), (64.0, 4095));
        // No stored levels (no sensor row, or black < 0 and white 0): the black level is measured
        // from the optical-black areas, the white level stays the decoder's.
        static UNKNOWN: [flashraw_camera_db::SensorInfo; 1] = [row(-1, 0)];
        for sensors in [&[][..], &UNKNOWN[..]] {
            let i = levels(camera(sensors), 0.0, Known::default());
            assert_eq!((i.white_level.values[0], i.black_from_masked), (4095, true));
            assert_eq!(i.masked_areas, vec![Rect::new(0, 0, 8, 32)]);
            // A black level the decoder found by itself is kept.
            let i = levels(camera(sensors), 32.0, Known::default());
            assert_eq!((i.black_level.values[0], i.black_from_masked), (32.0, false));
            // Without optical-black areas the black level stays the decoder's.
            let i = levels(Camera { black_areas_v: &[], ..camera(sensors) }, 0.0, Known::default());
            assert_eq!((i.black_level.values[0], i.black_from_masked), (0.0, false));
        }
    }

    #[test]
    fn db_cfa_strings() {
        assert_eq!(parse_db_cfa("RGGB"), Some(CfaPattern::RGGB));
        let x = parse_db_cfa("GGRGGB/GGBGGR/BRGRBG/GGBGGR/GGRGGB/RBGBRG").unwrap();
        assert!(x.is_xtrans());
        assert_eq!(layout_for(&x), SensorLayout::XTrans);
    }
}
