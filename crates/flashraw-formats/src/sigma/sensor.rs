//! The sensor planes of an X3F file as stored ([`FoveonSensor`]): every layer at its own
//! resolution and sample type, without the repairs, offsets, gains, replication or colour
//! conversion of a developed frame (the frame [`flashraw_core::RawDecoder::decode`] gives is
//! these planes put together and repaired).

use super::{Coding, Container, IMAGE_HEADER, Image, Job};
use flashraw_core::integrity::check_range;
use flashraw_core::{DataUnit, DecodeContext, Error, Limits, Profiler, Result, Stage, alloc_zeroed, par};

/// One of the three stacked photodiode layers, from the deepest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoveonLayer {
    /// The deepest layer (mostly long wavelengths).
    Bottom,
    Middle,
    /// The surface layer (mostly short wavelengths); the high-resolution layer of Quattro
    /// sensors.
    Top,
}

impl FoveonLayer {
    /// `"bottom"`, `"middle"` or `"top"`.
    pub fn name(self) -> &'static str {
        match self {
            FoveonLayer::Bottom => "bottom",
            FoveonLayer::Middle => "middle",
            FoveonLayer::Top => "top",
        }
    }
}

/// How the file codes its sensor data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FoveonCoding {
    /// Mapped 10-bit differences, Huffman coded row by row (SD9, SD10, early SD14, x530).
    Huffman,
    /// Mapped 10-bit differences in fixed-width words.
    Packed,
    /// Predicted differences of three full-resolution planes (DP, SD15 and Merrill bodies).
    True,
    /// Quattro bodies: planes of different sizes, predicted differences.
    Quattro,
}

/// The samples of a plane, row-major, `stride` samples per row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FoveonSamples {
    /// The difference codings: unsigned 16-bit sums (wrapping, as the coding defines).
    U16(Vec<u16>),
    /// The Huffman and packed codings: signed running sums, before the offset and the clamp
    /// at zero of the developed frame.
    I16(Vec<i16>),
}

/// One layer as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoveonPlane {
    pub layer: FoveonLayer,
    /// Coded columns and rows (which may be more than the developed frame uses).
    pub width: u32,
    pub height: u32,
    /// Samples from the start of a row to the start of the next.
    pub stride: u32,
    pub samples: FoveonSamples,
}

/// The three layers of an X3F file, bottom, middle, top.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoveonSensor {
    pub planes: [FoveonPlane; 3],
    pub coding: FoveonCoding,
    /// Size of the developed frame the file describes (the image section's size); Quattro
    /// bottom and middle planes cover it at half this resolution.
    pub frame_width: u32,
    pub frame_height: u32,
}

const LAYERS: [FoveonLayer; 3] = [FoveonLayer::Bottom, FoveonLayer::Middle, FoveonLayer::Top];

/// The sensor planes of an X3F file as stored.
pub fn sensor(data: &[u8], limits: &Limits, parallel: bool) -> Result<FoveonSensor> {
    if !super::probe(data) {
        return Err(Error::UnsupportedFormat("not an X3F file".into()));
    }
    let container = Container::parse(data)?;
    let (image, coding): (Image, Coding) =
        container.raw_image().ok_or_else(|| Error::UnsupportedFormat("X3F: no raw image section".into()))?;
    let (w, h) = (image.columns, image.rows);
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err(Error::corrupt(format!("X3F: raw image size {w}x{h}")));
    }
    limits.check_dims(w, h, 3)?;
    let sec = image.section;
    check_range(data.len(), DataUnit::Payload, sec.offset, sec.size).map_err(Error::truncated)?;
    let payload = &data[sec.offset + IMAGE_HEADER..sec.offset + sec.size];
    // The Polaroid x530 stores the layers top first.
    let top_first = container_is_x530(&container);
    let job = Job { data, image, coding, swap_rb: false, black_for_af: 0, active: flashraw_core::Rect::full(w, h) };
    let profiler = Profiler::new();
    let mut ctx = DecodeContext::new(&profiler);
    ctx.limits = *limits;
    ctx.parallel = parallel;
    let (coding, planes) = match coding {
        Coding::Huffman10 => {
            let n = w as usize * h as usize;
            let mut all = alloc_zeroed::<u16>(n * 3)?;
            job.decode_huffman10(payload, &ctx, false, &mut all)?;
            let mut split = Vec::with_capacity(3);
            for layer in 0..3 {
                let channel = if top_first { 2 - layer } else { layer };
                let mut samples = alloc_zeroed::<i16>(n)?;
                par::for_each_row_chunk(&mut samples, w as usize, 64, parallel, |first, chunk| {
                    let from = &all[first * w as usize * 3..][..chunk.len() * 3];
                    for (o, p) in chunk.iter_mut().zip(from.chunks_exact(3)) {
                        *o = p[channel] as i16;
                    }
                });
                split.push((w, h, FoveonSamples::I16(samples)));
            }
            let planes: [(u32, u32, FoveonSamples); 3] = split.try_into().map_err(|_| Error::corrupt("X3F: planes"))?;
            (if image.row_stride != 0 { FoveonCoding::Packed } else { FoveonCoding::Huffman }, planes)
        }
        Coding::True { quattro } => {
            let (diffs, _, _) = job.true_planes(payload, quattro, &ctx)?;
            let mut planes = Vec::with_capacity(3);
            for d in &diffs {
                let (cols, rows) = (d.cols(), d.rows());
                let mut out = alloc_zeroed::<u16>(cols.checked_mul(rows).ok_or_else(|| Error::corrupt("X3F: plane"))?)?;
                profiler.time(Stage::Predictor, || {
                    par::for_each_row_chunk(&mut out, cols.max(1), 32, parallel, |first, chunk| {
                        for (i, row) in chunk.chunks_exact_mut(cols.max(1)).enumerate() {
                            d.row(first + i, row);
                        }
                    });
                });
                planes.push((cols as u32, rows as u32, FoveonSamples::U16(out)));
            }
            let [a, b, c]: [(u32, u32, FoveonSamples); 3] =
                planes.try_into().map_err(|_| Error::corrupt("X3F: planes"))?;
            let planes = if top_first { [c, b, a] } else { [a, b, c] };
            (if quattro { FoveonCoding::Quattro } else { FoveonCoding::True }, planes)
        }
    };
    flashraw_core::cancel::check()?;
    let mut layers = LAYERS.into_iter();
    let planes = planes.map(|(width, height, samples)| FoveonPlane {
        layer: layers.next().expect("three layers"),
        width,
        height,
        stride: width,
        samples,
    });
    Ok(FoveonSensor { planes, coding, frame_width: w, frame_height: h })
}

fn container_is_x530(container: &Container) -> bool {
    let Some(section) = container.properties else { return false };
    let props = super::Properties(super::read_properties(section.available(container.data)));
    props.get("CAMMANUF").is_some_and(|m| m.eq_ignore_ascii_case("Polaroid"))
        && props.get("CAMMODEL").is_some_and(|m| m.eq_ignore_ascii_case("x530"))
}
