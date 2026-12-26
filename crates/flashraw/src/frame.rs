//! Decoded frames and decode statistics.

use crate::color::ColorSpace;
use crate::options::OutputFormat;
use flashraw_core::*;
use std::sync::Arc;

/// Pixel storage of a decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub enum RawPixelData {
    /// 8-bit samples ([`OutputFormat::Rgba8`]).
    U8(Vec<u8>),
    /// 16-bit integer samples ([`OutputFormat::RawU16`], [`OutputFormat::Rgb16`],
    /// [`OutputFormat::LinearRgb16`]).
    U16(Vec<u16>),
    /// IEEE 754 binary16 (half-float) samples, stored as their bit patterns
    /// ([`OutputFormat::LinearRgbF16`]): view them as `f16` / `Float16Array` / `numpy.float16`.
    F16(Vec<u16>),
    /// `f32` samples ([`OutputFormat::RawF32`], [`OutputFormat::NormalizedF32`],
    /// [`OutputFormat::LinearRgbF32`]).
    F32(Vec<f32>),
    /// Data resident on the GPU (`OutputFormat::Gpu*`, see `flashraw::gpu`); download with `RawFrame::download`.
    #[cfg(feature = "gpu")]
    Gpu(std::sync::Arc<flashraw_gpu::GpuImage>),
}

impl RawPixelData {
    /// Number of samples (bytes for RGBA8 data).
    pub fn len(&self) -> usize {
        match self {
            RawPixelData::U8(v) => v.len(),
            RawPixelData::U16(v) | RawPixelData::F16(v) => v.len(),
            RawPixelData::F32(v) => v.len(),
            #[cfg(feature = "gpu")]
            RawPixelData::Gpu(g) => g.len(),
        }
    }
    /// True if there are no samples.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The samples if stored as `u16` integers in host memory; `None` otherwise (also for
    /// half floats, see [`RawPixelData::as_f16_bits`]).
    pub fn as_u16(&self) -> Option<&[u16]> {
        match self {
            RawPixelData::U16(v) => Some(v),
            _ => None,
        }
    }
    /// The bit patterns of half-float samples in host memory; `None` otherwise.
    pub fn as_f16_bits(&self) -> Option<&[u16]> {
        match self {
            RawPixelData::F16(v) => Some(v),
            _ => None,
        }
    }
    /// The samples if stored as `f32` in host memory; `None` otherwise.
    pub fn as_f32(&self) -> Option<&[f32]> {
        match self {
            RawPixelData::F32(v) => Some(v),
            _ => None,
        }
    }
    /// The samples if stored as `u8` in host memory; `None` otherwise.
    pub fn as_u8(&self) -> Option<&[u8]> {
        match self {
            RawPixelData::U8(v) => Some(v),
            _ => None,
        }
    }
    /// Size of the sample data in bytes.
    pub fn byte_len(&self) -> usize {
        match self {
            RawPixelData::U8(v) => v.len(),
            RawPixelData::U16(v) | RawPixelData::F16(v) => v.len() * 2,
            RawPixelData::F32(v) => v.len() * 4,
            #[cfg(feature = "gpu")]
            RawPixelData::Gpu(g) => g.byte_len(),
        }
    }
}

/// Where the pixels of a [`RawFrame`] come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum FrameSource {
    /// Decoded from the sensor data (every decode, unless stated otherwise).
    #[default]
    Sensor,
    /// The embedded full-size preview, decoded because the sensor data could not be
    /// (see [`crate::DecodeOptions::preview_fallback`]). The frame then carries a
    /// [`crate::CorruptReason::PreviewFallback`] warning, and its calibration fields
    /// (levels, white balance, colour matrices) describe the 8-bit display-referred
    /// preview, not the sensor.
    Preview,
}

impl FrameSource {
    /// `"sensor"` or `"preview"`.
    pub fn name(self) -> &'static str {
        match self {
            FrameSource::Sensor => "sensor",
            FrameSource::Preview => "preview",
        }
    }
}

impl std::fmt::Display for FrameSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Which backend actually ran each part of the decode.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct BackendReport {
    /// e.g. "CPU AVX2 x16 threads"
    pub decode: String,
    /// Post-processing backend, if any ran.
    pub postprocess: Option<String>,
    /// SIMD kernel level used (e.g. `"AVX2"`), or `"scalar"`.
    pub simd: String,
    /// Worker threads available to the decode.
    pub threads: usize,
    /// GPU adapter description when the GPU backend ran; `None` otherwise.
    pub gpu_adapter: Option<String>,
    /// Why a decode that was given to the GPU ran on the CPU: the device was lost, hung or failed
    /// (`Backend::Auto` does it again on the CPU), or, for `Backend::Gpu`, the settings or the
    /// output are ones that only the CPU develops. `None` otherwise.
    pub gpu_fallback: Option<String>,
}

/// Timing and resource statistics for one decode.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DecodeStatistics {
    /// Which backends ran.
    pub backend: BackendReport,
    /// Per-stage wall-clock milliseconds, in pipeline order.
    pub stages: Vec<(Stage, f64)>,
    /// Total wall-clock milliseconds, including container parsing in `open`.
    pub total_ms: f64,
    /// Size of the input file.
    pub input_bytes: u64,
    /// Bytes of the output buffer.
    pub output_bytes: u64,
    /// DNG opcode lists: what was applied and what was not (empty without lists).
    pub opcodes: Vec<String>,
}

impl DecodeStatistics {
    /// Milliseconds recorded for stage `s` (summed over entries; 0 if it did not run).
    pub fn stage_ms(&self, s: Stage) -> f64 {
        self.stages.iter().filter(|(x, _)| *x == s).map(|(_, v)| v).sum()
    }
}

/// What the finished photo (`rgba8`, `rgb16` with the standard tone) does after the linear
/// image, for applications that tone it themselves. Multiply the linear values by
/// `2^exposure`, then apply `curve`; FlashRaw applies it in linear ProPhoto RGB to the largest
/// and smallest channel of each pixel and places the middle one between them, which keeps hues
/// ([tone design note](https://github.com/ybouane/flashraw/blob/main/docs/design/tone.md)).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToneHint {
    /// Brightness offset in stops: the file's DNG `BaselineExposure` (and its profile's offset
    /// when the curve is the file's), else the camera database's value for the model.
    /// [`crate::DecodeOptions::exposure`] is not part of it (the pixels already have it).
    pub exposure: f64,
    /// `[input, output]` points of the tone curve in linear light, ascending, from 0 to 1;
    /// interpolate linearly between them. FlashRaw's S-curve, or the file's `ProfileToneCurve`
    /// for DNGs that have a gain table map.
    pub curve: Vec<[f32; 2]>,
}

/// What a decode did with one DNG opcode ([`RawFrame::opcodes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(rename_all = "lowercase"))]
#[non_exhaustive]
pub enum OpcodeState {
    /// Applied to the samples of this frame.
    Applied,
    /// Not applied, and still to be applied by whoever continues from this frame: the output
    /// stops before the opcode's stage, the opcode lists were switched off, or the result
    /// stayed on the GPU.
    Pending,
    /// Not applied and not expected: an optional opcode that was not asked for or cannot be
    /// applied, one marked as skippable for previews in a half-size decode, or a warp that
    /// another entry replaces.
    Skipped,
}

impl OpcodeState {
    /// `"applied"`, `"pending"` or `"skipped"`.
    pub fn name(self) -> &'static str {
        match self {
            OpcodeState::Applied => "applied",
            OpcodeState::Pending => "pending",
            OpcodeState::Skipped => "skipped",
        }
    }
}

/// One entry of a DNG opcode list and what became of it. The parameters are in the file's
/// lists ([`crate::FrameInfo::opcodes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct OpcodeStatus {
    /// 1, 2 or 3: stored samples, linear samples, demosaiced camera RGB.
    pub list: u8,
    /// Position in the list.
    pub index: u32,
    /// Opcode id of the DNG specification.
    pub id: u32,
    /// Its name, `"Opcode<id>"` for unknown ids.
    pub name: String,
    /// Whether a reader may leave it out.
    pub optional: bool,
    /// Whether a reader may leave it out of previews.
    pub preview_skippable: bool,
    /// What the decode did.
    pub state: OpcodeState,
    /// Why it was not applied; empty when it was.
    pub reason: &'static str,
}

/// A decoded frame: sensor-domain samples plus everything needed to interpret them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RawFrame {
    /// Width of `data` in pixels: the region width for region decodes, the crop width
    /// for cropped RGB outputs, and after orientation for the display outputs
    /// ([`OutputFormat::Rgba8`], [`OutputFormat::Rgb16`]).
    pub width: u32,
    /// Height of `data` in pixels (see `width`).
    pub height: u32,
    /// Samples per pixel (1 for CFA/mono, 3 for the RGB outputs, 4 for RGBA8).
    pub cpp: u32,
    /// Region of `data` holding valid image pixels.
    pub active_area: Rect,
    /// Recommended default crop.
    pub crop: Rect,
    /// Origin of this frame in sensor-buffer coordinates (non-zero for region decodes).
    pub origin: (u32, u32),
    /// The samples, row-major with `cpp` interleaved samples per pixel.
    pub data: RawPixelData,
    /// The output format this frame was decoded to.
    pub output: OutputFormat,
    /// Significant bits per sample of the sensor data as stored in the file (e.g. 12 or 14).
    pub bits_per_sample: u8,
    /// CFA pattern anchored at sensor-buffer `(0, 0)` (use [`RawFrame::color_at`] for frame
    /// coordinates); `None` for RGB outputs and sensors without a CFA.
    pub cfa: Option<CfaPattern>,
    /// Sample layout; [`SensorLayout::Linear`] for RGB outputs.
    pub sensor_layout: SensorLayout,
    /// Masked (optical black) areas inside this frame, in frame coordinates; empty for RGB
    /// outputs.
    pub masked_areas: Vec<Rect>,
    /// Black level in raw sample units, anchored at sensor-buffer `(0, 0)` (measured from the
    /// masked areas when the format requires it). Scaled with the samples when floating-point
    /// data is converted for [`OutputFormat::RawU16`].
    pub black_level: BlackLevel,
    /// White (saturation) level in raw sample units; 16383 when floating-point data was
    /// scaled for [`OutputFormat::RawU16`].
    pub white_level: WhiteLevel,
    /// As-shot white balance; `None` when the file records none.
    pub white_balance: Option<WhiteBalance>,
    /// True when the camera already applied `white_balance` to the samples (Sony lossless
    /// YCbCr M/S, Nikon sNEF; see [`crate::FrameInfo::white_balance_applied`]). The RGB
    /// outputs then develop with unit multipliers; consumers of raw outputs must not apply
    /// `white_balance` again.
    pub white_balance_applied: bool,
    /// Why [`crate::DecodeOptions::white_balance`] or
    /// [`crate::DecodeOptions::white_balance_multipliers`] asked for another balance than the
    /// camera's and this decode kept the camera's; `None` when the request was followed. The
    /// frame is otherwise complete (this is not one of the [`RawFrame::warnings`]).
    pub white_balance_ignored: Option<&'static str>,
    /// Colour calibration of the camera.
    pub color_matrices: ColorMatrices,
    /// Orientation still to apply for display; [`Orientation::Normal`] for the display
    /// outputs ([`OutputFormat::Rgba8`], [`OutputFormat::Rgb16`]), which already have it
    /// applied (see [`OutputFormat::applies_orientation`]).
    pub orientation: Orientation,
    /// Normalised file metadata (as returned by [`crate::FlashRaw::metadata`]).
    pub metadata: RawMetadata,
    /// Timings and backends of this decode.
    pub stats: DecodeStatistics,
    /// Repairs made under [`crate::CorruptionPolicy::Recover`] (truncated strips/tiles
    /// zero-filled, ...), in unit order, and the substitution of the embedded preview
    /// ([`FrameSource::Preview`]). Empty for a complete decode of the sensor data.
    pub warnings: Vec<DecodeWarning>,
    /// Where the pixels come from: the sensor data, or the embedded preview when the
    /// preview fallback was used.
    pub source: FrameSource,
    /// Colour space of the RGB outputs: the requested [`crate::DecodeOptions::color_space`],
    /// [`ColorSpace::Custom`] when an output profile was used (see
    /// [`RawFrame::icc_profile`]), and [`ColorSpace::Srgb`] for sensor-domain outputs (which
    /// have no colour space) and for [`FrameSource::Preview`] frames (the embedded preview
    /// is passed through as sRGB).
    pub color_space: ColorSpace,
    /// ICC profile describing the RGB samples; `None` for the sensor-domain outputs and for
    /// preview frames.
    pub(crate) icc: Option<Arc<[u8]>>,
    /// How the finished photo would continue from a linear RGB output ([`ToneHint`]); `None`
    /// for other outputs, preview frames and decodes through a camera profile with its own tone
    /// curve.
    pub tone_hint: Option<ToneHint>,
    /// What the lens correction did; `None` unless
    /// [`crate::DecodeOptions::lens_correction`] was set or the file requires a warp.
    pub lens_correction: Option<crate::lens::LensReport>,
    /// The file's DNG opcodes, list by list, and what this decode did with each; empty for
    /// files without opcode lists.
    pub opcodes: Vec<OpcodeStatus>,
}

impl RawFrame {
    /// ICC profile describing the samples of an RGB output, for tagging files: the
    /// matrix/TRC profile of the colour space (a display curve for [`OutputFormat::Rgba8`]
    /// and [`OutputFormat::Rgb16`], a linear one for the linear outputs) or the output
    /// profile that was used. `None` for sensor-domain outputs and preview frames.
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.icc.as_deref()
    }
    /// Width of the frame in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }
    /// Height of the frame in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }
    /// Timings and backends of this decode.
    pub fn stats(&self) -> &DecodeStatistics {
        &self.stats
    }
    /// Repairs made under [`crate::CorruptionPolicy::Recover`]; empty for a complete decode.
    pub fn warnings(&self) -> &[DecodeWarning] {
        &self.warnings
    }
    /// True when some samples hold no decoded data (recovered from corrupt or truncated
    /// input, see [`RawFrame::warnings`]).
    pub fn is_incomplete(&self) -> bool {
        !self.warnings.is_empty()
    }
    /// Normalised file metadata.
    pub fn metadata(&self) -> &RawMetadata {
        &self.metadata
    }
    /// Sample slice for u16 outputs.
    pub fn as_u16(&self) -> Option<&[u16]> {
        self.data.as_u16()
    }
    /// Sample slice for f32 outputs.
    pub fn as_f32(&self) -> Option<&[f32]> {
        self.data.as_f32()
    }
    /// Sample slice for 8-bit outputs ([`OutputFormat::Rgba8`]).
    pub fn as_u8(&self) -> Option<&[u8]> {
        self.data.as_u8()
    }
    /// Half-float bit patterns for [`OutputFormat::LinearRgbF16`].
    pub fn as_f16_bits(&self) -> Option<&[u16]> {
        self.data.as_f16_bits()
    }
    /// CFA colour at frame coordinates (accounts for region origin).
    pub fn color_at(&self, x: u32, y: u32) -> Option<CfaColor> {
        self.cfa.map(|p| p.color_at((x + self.origin.0) as usize, (y + self.origin.1) as usize))
    }
    /// FNV-1a 64 hash over the little-endian bytes of u16 samples in `rect` (all
    /// components). Reported by `flashraw verify` for regression testing.
    pub fn hash_u16(&self, rect: Rect) -> Option<u64> {
        let d = self.as_u16()?;
        let cpp = self.cpp as usize;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let r = rect.clamp_to(self.width, self.height);
        for y in r.y as usize..r.bottom() as usize {
            let row = &d
                [(y * self.width as usize + r.x as usize) * cpp..(y * self.width as usize + r.right() as usize) * cpp];
            for &v in row {
                h ^= (v & 0xff) as u64;
                h = h.wrapping_mul(FNV_PRIME);
                h ^= (v >> 8) as u64;
                h = h.wrapping_mul(FNV_PRIME);
            }
        }
        Some(h)
    }
}
