//! C-visible enums and plain structs, plus the size-versioned struct protocol.
//!
//! Enums are `#[repr(i32)]` so the header can declare them as `int32_t` typedefs. Values
//! arriving *from* C are always read as `int32_t` and validated (an out-of-range enum value
//! is an `INVALID_ARGUMENT` error, never undefined behaviour).

use crate::error::{FfiError, FfiResult};
use flashraw::{
    Backend, CfaColor, ColorSource, ColorSpace, CorruptionPolicy, Demosaic, OutputFormat, PreviewEncoding, PreviewKind,
    Rect, RenderingIntent, SensorLayout, Stage,
};

/// Execution backend (`flashraw_decode_options.backend`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_backend {
    /// Fastest available backend (CPU SIMD + threads unless the GPU backend is compiled in
    /// and predicted to win). The default.
    FLASHRAW_BACKEND_AUTO = 0,
    /// Portable scalar CPU code.
    FLASHRAW_BACKEND_CPU = 1,
    /// CPU with explicit SIMD kernels.
    FLASHRAW_BACKEND_CPU_SIMD = 2,
    /// GPU compute (needs a build with the `gpu` feature and an adapter).
    FLASHRAW_BACKEND_GPU = 3,
}

/// What a decode produces (`flashraw_decode_options.output`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_output_format {
    /// Not chosen yet (what `flashraw_decode_options_init()` sets): `flashraw_decode()` fails
    /// with `FLASHRAW_ERROR_INVALID_ARGUMENT` until an output is set.
    FLASHRAW_OUTPUT_UNSPECIFIED = -1,
    /// Sensor samples as stored, `uint16_t` (floating-point data is scaled to 16 bits).
    FLASHRAW_OUTPUT_RAW_U16 = 0,
    /// Sensor samples as `float`, not normalised.
    FLASHRAW_OUTPUT_RAW_F32 = 1,
    /// Black-subtracted, white-normalised sensor samples in [0, 1] (`float`, CFA layout kept).
    FLASHRAW_OUTPUT_NORMALIZED_F32 = 2,
    /// Demosaiced, white-balanced linear RGB with sRGB primaries, 3 `float`s per pixel. Sensor
    /// orientation (`flashraw_frame_orientation()` says what to apply).
    FLASHRAW_OUTPUT_LINEAR_RGB_F32 = 3,
    /// Display-ready 8-bit sRGB RGBA, orientation applied.
    FLASHRAW_OUTPUT_RGBA8 = 4,
    /// Display-ready 16-bit sRGB RGB (3 `uint16_t` per pixel, no alpha), orientation applied.
    FLASHRAW_OUTPUT_RGB16 = 5,
    /// `FLASHRAW_OUTPUT_LINEAR_RGB_F32` as 16-bit integers: [0, 1] clipped and scaled to
    /// [0, 65535], 3 `uint16_t` per pixel. Sensor orientation.
    FLASHRAW_OUTPUT_LINEAR_RGB16 = 6,
    /// `FLASHRAW_OUTPUT_LINEAR_RGB_F32` as IEEE half floats (`FLASHRAW_SAMPLE_F16`), half the
    /// memory; values beyond +-65504 saturate. Sensor orientation.
    FLASHRAW_OUTPUT_LINEAR_RGB_F16 = 7,
}

/// Demosaic algorithm for the RGB outputs (`flashraw_decode_options.demosaic`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_demosaic {
    /// Bilinear interpolation, the fastest full-resolution demosaic.
    FLASHRAW_DEMOSAIC_BILINEAR = 0,
    /// 2x2 superpixel binning: half resolution, fastest.
    FLASHRAW_DEMOSAIC_HALF_SIZE = 1,
    /// Edge-aware 7x7 filters for Bayer and X-Trans sensors (other sensors: bilinear). Several
    /// times slower than bilinear, far fewer artefacts; also runs on the GPU backend.
    FLASHRAW_DEMOSAIC_EDGE_AWARE = 2,
    /// Homogeneity-directed interpolation for Bayer sensors (other sensors: edge-aware where it exists, else bilinear); also runs on the GPU backend.
    FLASHRAW_DEMOSAIC_AHD = 3,
    /// The best validated algorithm for the sensor (AHD on Bayer sensors, edge-aware on X-Trans, bilinear on other patterns). The default. May change between minor versions.
    FLASHRAW_DEMOSAIC_AUTO = 4,
    /// Patterned pixel grouping for Bayer sensors (other sensors: error). CPU only (the GPU backend decodes on the CPU for it).
    FLASHRAW_DEMOSAIC_PPG = 5,
    /// Ratio-corrected demosaic for Bayer sensors, experimental (other sensors: error). CPU only.
    FLASHRAW_DEMOSAIC_RCD = 6,
}

/// White balance of the RGB outputs (`flashraw_decode_options.white_balance`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_white_balance {
    /// The camera's balance recorded in the file. The default.
    FLASHRAW_WHITE_BALANCE_AS_SHOT = 0,
    /// Refine the camera's balance over the near-neutral areas of the frame. CPU only (the GPU backend decodes on the CPU for it).
    FLASHRAW_WHITE_BALANCE_AUTO = 1,
    /// Daylight (D65) from the file's colour matrix. CPU only.
    FLASHRAW_WHITE_BALANCE_DAYLIGHT = 2,
}

/// Smoothing of the edge-aware demosaic (`flashraw_decode_options.noise_reduction`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_noise_reduction {
    /// Estimated from the noise of the frame; none on clean frames. The default.
    FLASHRAW_NOISE_REDUCTION_AUTO = 0,
    /// No smoothing.
    FLASHRAW_NOISE_REDUCTION_OFF = 1,
    /// At least a quarter of the way to the local mean. CPU only.
    FLASHRAW_NOISE_REDUCTION_LOW = 2,
    /// At least half way. CPU only.
    FLASHRAW_NOISE_REDUCTION_MEDIUM = 3,
    /// At least four fifths of the way. CPU only.
    FLASHRAW_NOISE_REDUCTION_HIGH = 4,
}

/// Clipped highlights of the RGB outputs (`flashraw_decode_options.highlights`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_highlights {
    /// Clamp each channel at the white level; partly clipped pixels keep a colour cast.
    FLASHRAW_HIGHLIGHTS_CLIP = 0,
    /// Fade pixels at or near sensor saturation to white.
    FLASHRAW_HIGHLIGHTS_NEUTRAL = 1,
    /// Scale pixels that exceed the white level after white balance down together (keeps their
    /// colour); pixels at or near sensor saturation fade to white. CPU only.
    FLASHRAW_HIGHLIGHTS_BLEND = 2,
    /// Rebuild clipped channels from the colour around them; pixels with no channel left turn
    /// white. CPU only.
    FLASHRAW_HIGHLIGHTS_RECONSTRUCT = 3,
    /// The recommended handling, today clip; it may change between minor versions. The default
    /// (`flashraw_decode_options_init`).
    FLASHRAW_HIGHLIGHTS_AUTO = 4,
}

/// Tone of the display outputs (`flashraw_decode_options.tone`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_tone {
    /// No tone curve: the linear values go through the transfer curve of the output colour space
    /// only (the output before 0.5.0).
    FLASHRAW_TONE_LINEAR = 0,
    /// The camera's brightness offset (the DNG baseline exposure, for other formats the offset the
    /// camera database measured for the model), then an S-curve that lifts the mid-tones and rolls
    /// the highlights off to white, without shifting hues: a natural
    /// photographic look. Applies to `FLASHRAW_OUTPUT_RGBA8` and `FLASHRAW_OUTPUT_RGB16`; skipped with a
    /// camera profile that has its own tone curve.
    FLASHRAW_TONE_STANDARD = 1,
    /// Standard for the display outputs, none for the linear ones. The default
    /// (`flashraw_decode_options_init`).
    FLASHRAW_TONE_AUTO = 2,
}

/// Behaviour on truncated or corrupt sensor data (`flashraw_decode_options.corruption_policy`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_corruption_policy {
    /// Decode what is present, zero-fill the rest and report it as frame warnings
    /// (`flashraw_frame_is_incomplete()`). The default.
    FLASHRAW_CORRUPTION_RECOVER = 0,
    /// Fail with `FLASHRAW_ERROR_CORRUPT_FILE`.
    FLASHRAW_CORRUPTION_STRICT = 1,
}

/// Colour space of the RGB outputs (`flashraw_decode_options.color_space`,
/// `flashraw_frame_color_space()`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_color_space {
    /// sRGB: Rec.709 primaries, D65, sRGB curve. The default.
    FLASHRAW_COLOR_SPACE_SRGB = 0,
    /// Display P3: DCI-P3 primaries, D65, sRGB curve.
    FLASHRAW_COLOR_SPACE_DISPLAY_P3 = 1,
    /// Adobe RGB (1998): D65, gamma 563/256.
    FLASHRAW_COLOR_SPACE_ADOBE_RGB = 2,
    /// ProPhoto RGB: D50, gamma 1.8 with a linear toe.
    FLASHRAW_COLOR_SPACE_PROPHOTO = 3,
    /// ITU-R BT.2020 primaries, D65, BT.709/BT.2020 OETF.
    FLASHRAW_COLOR_SPACE_REC2020 = 4,
    /// Described by an ICC output profile only (frames; not valid as an option).
    FLASHRAW_COLOR_SPACE_CUSTOM = 255,
}

/// Rendering intent for `flashraw_decode_options.output_profile`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_rendering_intent {
    /// Perceptual. The default.
    FLASHRAW_INTENT_PERCEPTUAL = 0,
    /// Relative colorimetric.
    FLASHRAW_INTENT_RELATIVE = 1,
    /// Saturation.
    FLASHRAW_INTENT_SATURATION = 2,
    /// Absolute colorimetric.
    FLASHRAW_INTENT_ABSOLUTE = 3,
}

/// Where a frame's pixels come from (`flashraw_frame_source()`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_pixel_source {
    /// Decoded from the sensor data.
    FLASHRAW_SOURCE_SENSOR = 0,
    /// The embedded full-size preview (`flashraw_decode_options.preview_fallback`); the frame
    /// also carries a `preview-fallback` warning.
    FLASHRAW_SOURCE_PREVIEW = 1,
}

/// Element type of a frame's sample buffer.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_sample_type {
    /// `uint8_t` (RGBA8 output).
    FLASHRAW_SAMPLE_U8 = 1,
    /// `uint16_t` (raw-u16, rgb16 and linear-rgb16 outputs).
    FLASHRAW_SAMPLE_U16 = 2,
    /// `float` (raw-f32, normalized and linear-rgb outputs).
    FLASHRAW_SAMPLE_F32 = 3,
    /// IEEE 754 binary16 (half float) bit patterns in `uint16_t` (linear-rgb-f16 output).
    FLASHRAW_SAMPLE_F16 = 4,
}

/// Colour of one CFA site (DNG colour indices, plus emerald).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_cfa_color {
    FLASHRAW_CFA_RED = 0,
    FLASHRAW_CFA_GREEN = 1,
    FLASHRAW_CFA_BLUE = 2,
    FLASHRAW_CFA_CYAN = 3,
    FLASHRAW_CFA_MAGENTA = 4,
    FLASHRAW_CFA_YELLOW = 5,
    FLASHRAW_CFA_WHITE = 6,
    FLASHRAW_CFA_EMERALD = 7,
}

/// How samples are arranged on the sensor.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_sensor_layout {
    /// 2x2 Bayer CFA, one sample per pixel.
    FLASHRAW_LAYOUT_BAYER = 0,
    /// 6x6 X-Trans CFA, one sample per pixel.
    FLASHRAW_LAYOUT_XTRANS = 1,
    /// Quad Bayer (2x2 same-colour blocks in a 4x4 repeat).
    FLASHRAW_LAYOUT_QUAD_BAYER = 2,
    /// Any other repeating CFA (CYGM, RGBE, ...).
    FLASHRAW_LAYOUT_OTHER_CFA = 3,
    /// No CFA: one luminance sample per pixel.
    FLASHRAW_LAYOUT_MONOCHROME = 4,
    /// Three or more samples per pixel (linear DNG, sRAW, RGB outputs).
    FLASHRAW_LAYOUT_LINEAR = 5,
    /// Layered (Foveon) sensor, three samples per pixel.
    FLASHRAW_LAYOUT_FOVEON = 6,
    /// A layout added after this ABI version.
    FLASHRAW_LAYOUT_UNKNOWN = 255,
}

/// Encoding of an embedded preview.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_preview_encoding {
    FLASHRAW_PREVIEW_JPEG = 0,
    /// Uncompressed 8-bit RGB, `width * height * 3` bytes.
    FLASHRAW_PREVIEW_RGB8 = 1,
    FLASHRAW_PREVIEW_YCBCR422 = 2,
    FLASHRAW_PREVIEW_JPEG_XL = 3,
    FLASHRAW_PREVIEW_HEIF = 4,
    FLASHRAW_PREVIEW_UNKNOWN = 255,
}

/// What the container labels a preview as.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_preview_kind {
    FLASHRAW_PREVIEW_KIND_THUMBNAIL = 0,
    FLASHRAW_PREVIEW_KIND_PREVIEW = 1,
    FLASHRAW_PREVIEW_KIND_FULL_SIZE = 2,
    FLASHRAW_PREVIEW_KIND_UNKNOWN = 255,
}

/// Which colour matrix list to query.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_matrix_kind {
    /// XYZ -> camera matrices (DNG ColorMatrix1/2/3 or database matrix).
    FLASHRAW_MATRIX_COLOR = 0,
    /// Camera -> XYZ (D50) forward matrices (DNG ForwardMatrix1/2/3).
    FLASHRAW_MATRIX_FORWARD = 1,
    /// Per-camera calibration (DNG CameraCalibration1/2/3).
    FLASHRAW_MATRIX_CALIBRATION = 2,
}

/// Where the colour calibration came from.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_color_source {
    FLASHRAW_COLOR_SOURCE_NONE = 0,
    /// Embedded in the file.
    FLASHRAW_COLOR_SOURCE_FILE = 1,
    /// From the FlashRaw camera database.
    FLASHRAW_COLOR_SOURCE_CAMERA_DB = 2,
    FLASHRAW_COLOR_SOURCE_UNKNOWN = 255,
}

/// Pipeline stage of a timing entry.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_stage {
    FLASHRAW_STAGE_CONTAINER_PARSE = 0,
    FLASHRAW_STAGE_METADATA = 1,
    FLASHRAW_STAGE_ENTROPY_DECODE = 2,
    FLASHRAW_STAGE_UNPACK = 3,
    FLASHRAW_STAGE_PREDICTOR = 4,
    FLASHRAW_STAGE_CALIBRATION = 5,
    FLASHRAW_STAGE_POSTPROCESS = 6,
    FLASHRAW_STAGE_GPU_UPLOAD = 7,
    FLASHRAW_STAGE_GPU_COMPUTE = 8,
    FLASHRAW_STAGE_GPU_DOWNLOAD = 9,
    FLASHRAW_STAGE_PREVIEW = 10,
    /// Creating GPU pipelines.
    FLASHRAW_STAGE_GPU_COMPILE = 11,
    FLASHRAW_STAGE_OTHER = 255,
}

/// Metadata strings available through `flashraw_file_string()`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_string_key {
    /// Make as recorded in the file.
    FLASHRAW_STRING_MAKE = 0,
    /// Model as recorded in the file.
    FLASHRAW_STRING_MODEL = 1,
    /// Normalised make (e.g. "Nikon" for "NIKON CORPORATION").
    FLASHRAW_STRING_CANONICAL_MAKE = 2,
    /// Normalised model.
    FLASHRAW_STRING_CANONICAL_MODEL = 3,
    /// "<canonical make> <canonical model>".
    FLASHRAW_STRING_CAMERA = 4,
    /// Container format name ("DNG", "NEF", "CR3", ...).
    FLASHRAW_STRING_FORMAT = 5,
    /// Compression scheme name.
    FLASHRAW_STRING_COMPRESSION = 6,
    FLASHRAW_STRING_SOFTWARE = 7,
    FLASHRAW_STRING_FIRMWARE = 8,
    /// Camera body serial number.
    FLASHRAW_STRING_SERIAL = 9,
    FLASHRAW_STRING_ARTIST = 10,
    FLASHRAW_STRING_COPYRIGHT = 11,
    /// Capture time, `YYYY-MM-DDTHH:MM:SS[.sss][+HH:MM]`.
    FLASHRAW_STRING_CAPTURE_TIME = 12,
    FLASHRAW_STRING_LENS_MAKE = 13,
    FLASHRAW_STRING_LENS_MODEL = 14,
    FLASHRAW_STRING_LENS_SERIAL = 15,
    /// DNG UniqueCameraModel.
    FLASHRAW_STRING_UNIQUE_CAMERA_MODEL = 16,
}

/// Number of `flashraw_string_key` values.
pub(crate) const STRING_KEYS: usize = 17;

/// A rectangle in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct flashraw_rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<Rect> for flashraw_rect {
    fn from(r: Rect) -> Self {
        flashraw_rect { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

impl From<flashraw_rect> for Rect {
    fn from(r: flashraw_rect) -> Self {
        Rect::new(r.x, r.y, r.width, r.height)
    }
}

/// A repeating CFA pattern, anchored at sensor-buffer (0, 0).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_cfa {
    /// Pattern width (2 for Bayer, 6 for X-Trans; at most 8).
    pub width: u32,
    /// Pattern height.
    pub height: u32,
    /// `width * height` `flashraw_cfa_color` values, row-major; the rest is zero.
    pub colors: [u8; 64],
}

/// Black level description (values via the `values` array of the getter).
///
/// The black for sample `c` of pixel `(x, y)` is
/// `values[((y % rows) * cols + (x % cols)) * samples + (c % samples)]`, plus per-row and
/// per-column deltas when `has_deltas` is set (available in the metadata JSON).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct flashraw_black_level {
    pub rows: u32,
    pub cols: u32,
    pub samples: u32,
    /// Number of pattern values (`rows * cols * samples`).
    pub count: u32,
    /// Mean of the pattern.
    pub mean: f32,
    /// Non-zero when per-row / per-column deltas exist (DNG BlackLevelDeltaV/H).
    pub has_deltas: u32,
}

/// One colour matrix.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_color_matrix {
    /// EXIF LightSource / DNG CalibrationIlluminant code (21 = D65, 17 = A, ...).
    pub illuminant: u32,
    /// Rows (camera channels for colour matrices).
    pub rows: u32,
    /// Columns.
    pub cols: u32,
    /// `rows * cols` coefficients, row-major.
    pub values: [f32; 16],
}

/// An embedded preview (size-versioned output struct: set `size` before the call).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct flashraw_preview_info {
    /// `sizeof(flashraw_preview_info)`, set by the caller.
    pub size: u32,
    /// Width in pixels as stored (0 if unknown).
    pub width: u32,
    /// Height in pixels as stored (0 if unknown).
    pub height: u32,
    /// `flashraw_preview_encoding`.
    pub encoding: i32,
    /// `flashraw_preview_kind`.
    pub kind: i32,
    /// EXIF orientation (1-8) to apply to the preview's pixels.
    pub orientation: u32,
    /// Byte offset of the preview in the file.
    pub offset: u64,
    /// Length of the preview in bytes.
    pub length: u64,
}

/// Decode statistics (size-versioned output struct: set `size` before the call).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct flashraw_decode_stats {
    /// `sizeof(flashraw_decode_stats)`, set by the caller.
    pub size: u32,
    /// Worker threads available to the decode.
    pub threads: u32,
    /// Wall-clock milliseconds, including container parsing.
    pub total_ms: f64,
    /// Size of the input in bytes.
    pub input_bytes: u64,
    /// Size of the output buffer in bytes.
    pub output_bytes: u64,
    /// Milliseconds per `flashraw_stage` (index = stage value, 0..=10).
    pub stage_ms: [f64; 11],
}

/// Options for opening a file (size-versioned input struct; see
/// `flashraw_open_options_init()`). Pass NULL for the defaults.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_open_options {
    /// `sizeof(flashraw_open_options)`.
    pub size: u32,
    /// Maximum width or height of a decoded image (0 = default, 65535).
    pub max_dimension: u32,
    /// Maximum number of samples in a decoded image (0 = default, 320 million).
    pub max_samples: u64,
    /// Sigma X3F files: how much of the CAMF block to read. 0 (default): what developing
    /// needs; 1: nothing (`flashraw_file_camf()` finds none); 2: all of it, alongside the
    /// sensor planes.
    pub camf: u32,
    /// Non-zero: `flashraw_file_camf()` fails on a damaged block instead of giving what
    /// parses.
    pub strict_camf: u32,
}

/// Options for `flashraw_decode()` (size-versioned input struct; see
/// `flashraw_decode_options_init()`). Set `output` after the init: it has no default, so NULL
/// options make `flashraw_decode()` fail.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_decode_options {
    /// `sizeof(flashraw_decode_options)`, set by `flashraw_decode_options_init()`.
    pub size: u32,
    /// `flashraw_backend`. Default `FLASHRAW_BACKEND_AUTO`.
    pub backend: i32,
    /// `flashraw_output_format`. Default `FLASHRAW_OUTPUT_RAW_U16`.
    pub output: i32,
    /// `flashraw_demosaic`. Default `FLASHRAW_DEMOSAIC_AUTO`.
    pub demosaic: i32,
    /// `flashraw_corruption_policy`. Default `FLASHRAW_CORRUPTION_RECOVER`.
    pub corruption_policy: i32,
    /// Worker threads; 0 = all cores (default), 1 = single-threaded.
    pub threads: u32,
    /// Non-zero: crop RGB outputs to the recommended default crop (default 1). Raw outputs
    /// are never cropped implicitly.
    pub crop: i32,
    /// Non-zero: apply DNG opcode lists (default 1).
    pub apply_opcodes: i32,
    /// Non-zero: decode only `region`.
    pub use_region: i32,
    /// Region to decode, in sensor-buffer coordinates (used when `use_region` is non-zero).
    pub region: flashraw_rect,
    /// Maximum width or height (0 = the file's open limit).
    pub max_dimension: u32,
    /// Maximum number of samples (0 = the file's open limit).
    pub max_samples: u64,
    /// RGB outputs: exposure in EV, applied to linear values after the colour conversion and
    /// before the black/white points and the output encoding (range [-32, 32]; default 0).
    pub exposure: f32,
    /// RGB outputs: linear value (after exposure) mapped to black (default 0).
    pub black_point: f32,
    /// RGB outputs: linear value (after exposure) mapped to white; must be above
    /// `black_point` (default 1). Integer outputs clip outside [black, white].
    pub white_point: f32,
    /// Non-zero: when the sensor data cannot be decoded (`FLASHRAW_ERROR_UNSUPPORTED_COMPRESSION`,
    /// a mode FlashRaw does not implement yet), RGB outputs return the embedded full-size preview
    /// instead (`flashraw_frame_source()` is then `FLASHRAW_SOURCE_PREVIEW`). Default 0: the
    /// error is returned.
    pub preview_fallback: i32,
    /// `flashraw_color_space` of the RGB outputs. Default `FLASHRAW_COLOR_SPACE_SRGB`.
    pub color_space: i32,
    /// `flashraw_rendering_intent` for `output_profile`. Default perceptual.
    pub intent: i32,
    /// Non-zero: black point compensation for `output_profile` (profiles with lookup
    /// tables). Default 0.
    pub black_point_compensation: i32,
    /// `flashraw_highlights` of the RGB outputs. Default `FLASHRAW_HIGHLIGHTS_CLIP` (0; this
    /// field was reserved and zero before).
    pub highlights: i32,
    /// ICC profile to convert the RGB outputs to instead of `color_space` (NULL: none).
    /// Needs a build with ICC support (`flashraw_icc_supported()`); read during
    /// `flashraw_decode()` only, so it need not outlive the call.
    pub output_profile: *const u8,
    /// Size of `output_profile` in bytes.
    pub output_profile_len: usize,
    /// `flashraw_white_balance` of the RGB outputs. Default `FLASHRAW_WHITE_BALANCE_AS_SHOT` (0;
    /// absent from callers built against an older header).
    pub white_balance: i32,
    /// Non-zero: correct the lateral chromatic aberration of Bayer frames (RGB outputs, CPU
    /// only). Default 0 (this field was reserved and zero before).
    pub chromatic_aberration: i32,
    /// DNG camera profile (`.dcp` file contents) to render the RGB outputs with (NULL: none).
    /// Replaces the file's colour matrices and applies the profile's hue/sat map, look table
    /// and tone curve. CPU only (the GPU backend decodes on the CPU for it). Read during
    /// `flashraw_decode()` only. An invalid profile fails with
    /// `FLASHRAW_ERROR_INVALID_ARGUMENT` or `FLASHRAW_ERROR_UNSUPPORTED_FORMAT`.
    pub camera_profile: *const u8,
    /// Size of `camera_profile` in bytes.
    pub camera_profile_len: usize,
    /// Non-zero: use the camera profile embedded in the DNG being decoded (an error when it
    /// has none). Not combinable with `camera_profile`. Default 0.
    pub camera_profile_embedded: i32,
    /// `flashraw_noise_reduction` of the edge-aware demosaic. Default
    /// `FLASHRAW_NOISE_REDUCTION_AUTO` (0; this field was reserved and zero before).
    pub noise_reduction: i32,
    /// Red, green and blue multipliers of the camera RGB, replacing `white_balance` (RGB outputs,
    /// three-colour sensors, CPU only). All zero (the default): not set; otherwise all three must
    /// be positive and finite.
    pub white_balance_multipliers: [f32; 3],
    /// A `flashraw_cancel_token` (NULL: the decode cannot be stopped). Calling
    /// `flashraw_cancel_token_cancel()` on it from any thread makes `flashraw_decode()` return
    /// `FLASHRAW_ERROR_CANCELLED` soon after, without a frame. The token is only read during
    /// the call; it must stay alive until `flashraw_decode()` has returned.
    pub cancel: *const crate::cancel::flashraw_cancel_token,
    /// Brightness noise reduction of the RGB outputs, 0 (the default, none) to 1. The noise is
    /// measured on the image itself; 0.5 is a moderate setting that keeps the finest grain, 1
    /// removes all the noise it measures. Values outside [0, 1] are clamped; NaN fails with
    /// `FLASHRAW_ERROR_INVALID_ARGUMENT`. Runs on the CPU and on the GPU backend.
    pub luma_noise_reduction: f32,
    /// Colour noise reduction of the RGB outputs, 0 (the default, none) to 1; 0.5 matches the
    /// colour noise reduction raw developers apply by default. Runs on the CPU and on the GPU
    /// backend.
    pub chroma_noise_reduction: f32,
    /// `flashraw_tone` of the display outputs. Default `FLASHRAW_TONE_AUTO` (2), also for callers
    /// built against a header without this field.
    pub tone: i32,
    /// Reserved, zero. (It was the padding at the end of the previous layout on 64-bit targets,
    /// so it is never read: its bytes are not initialised by callers built against that header.)
    pub reserved2: u32,
    /// Non-zero: apply the DNG gain table map to the linear float outputs (`linear-rgb`,
    /// `linear-rgb-f16`), for callers doing their own tone mapping: the baseline exposure is used
    /// to look the gain up but not applied. The display outputs apply the map anyway;
    /// `linear-rgb16` fails with `FLASHRAW_ERROR_INVALID_ARGUMENT`. Default 0.
    pub apply_gain_table_map: i32,
    /// Reserved, zero.
    pub reserved3: u32,
    /// Lens correction of the RGB outputs from the calibration the camera embedded in the file:
    /// a combination of `FLASHRAW_LENS_*` flags; 0 (the default, also for callers built against
    /// an older header) applies none. The GPU backend does it too, except for a region, with
    /// noise reduction or a gain table map, and DNG pixel opcodes among the lens operations.
    pub lens_correction: u32,
    /// `flashraw_lens_crop`. Default `FLASHRAW_LENS_CROP_PRESERVE` (0).
    pub lens_crop: i32,
    /// `flashraw_lens_resampling`. Default `FLASHRAW_LENS_RESAMPLING_BICUBIC` (0).
    pub lens_resampling: i32,
    /// How much of the distortion correction to apply, 0 to 2 (default 1).
    pub lens_distortion_strength: f32,
    /// How much of the chromatic aberration correction to apply, 0 to 2 (default 1).
    pub lens_aberration_strength: f32,
    /// How much of the vignetting correction to apply, 0 to 2 (default 1).
    pub lens_vignetting_strength: f32,
    /// Non-zero: let `FLASHRAW_BACKEND_GPU` and GPU-resident outputs run on a software
    /// adapter, which they refuse by default. `FLASHRAW_ERROR_INVALID_ARGUMENT` where no GPU
    /// is forced. Default 0.
    pub allow_software_gpu: u32,
    /// `flashraw_lens_policy` of the lens correction. Default `FLASHRAW_LENS_POLICY_ON` (0).
    pub lens_policy: i32,
    /// Maximum pixels of the result (0, the default: no limit of its own).
    pub max_output_pixels: u64,
    /// Maximum estimated working memory of the decode in bytes (0, the default: no limit).
    pub max_memory: u64,
}

/// `flashraw_decode_options.lens_correction`: correct geometric distortion.
pub const FLASHRAW_LENS_DISTORTION: u32 = 1;
/// `flashraw_decode_options.lens_correction`: correct lateral chromatic aberration.
pub const FLASHRAW_LENS_CHROMATIC_ABERRATION: u32 = 2;
/// `flashraw_decode_options.lens_correction`: correct vignetting.
pub const FLASHRAW_LENS_VIGNETTING: u32 = 4;
/// `flashraw_decode_options.lens_correction`: also apply interpretations that samples do not
/// confirm (`FLASHRAW_CORRECTION_UNVALIDATED_MODEL`).
pub const FLASHRAW_LENS_EXPERIMENTAL: u32 = 8;

/// Whether the camera's own correction settings count (`flashraw_decode_options.lens_policy`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_lens_policy {
    /// Correct everything asked for that the file has calibration for (the default).
    FLASHRAW_LENS_POLICY_ON = 0,
    /// Correct only what the camera corrected in its own picture.
    FLASHRAW_LENS_POLICY_CAMERA = 1,
    /// Correct nothing.
    FLASHRAW_LENS_POLICY_OFF = 2,
}

/// The area returned after a geometric correction (`flashraw_decode_options.lens_crop`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_lens_crop {
    /// The same size as without correction.
    FLASHRAW_LENS_CROP_PRESERVE = 0,
    /// The largest centred rectangle of the same shape the recorded image fills.
    FLASHRAW_LENS_CROP_AUTO = 1,
    /// A canvas holding the whole corrected field of view.
    FLASHRAW_LENS_CROP_EXPAND = 2,
}

/// Resampling of a geometric correction (`flashraw_decode_options.lens_resampling`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_lens_resampling {
    /// Catmull-Rom cubic (the default).
    FLASHRAW_LENS_RESAMPLING_BICUBIC = 0,
    /// Two by two samples.
    FLASHRAW_LENS_RESAMPLING_BILINEAR = 1,
    /// Lanczos with three lobes.
    FLASHRAW_LENS_RESAMPLING_LANCZOS3 = 2,
}

/// Where a file's lens calibration comes from (`flashraw_lens_info.source`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_lens_source {
    FLASHRAW_LENS_SOURCE_NONE = 0,
    FLASHRAW_LENS_SOURCE_DNG = 1,
    FLASHRAW_LENS_SOURCE_SONY = 2,
    FLASHRAW_LENS_SOURCE_PANASONIC = 3,
    FLASHRAW_LENS_SOURCE_OLYMPUS = 4,
    FLASHRAW_LENS_SOURCE_FUJIFILM = 5,
    FLASHRAW_LENS_SOURCE_NIKON = 6,
    FLASHRAW_LENS_SOURCE_CANON = 7,
}

/// Whether one correction can be had from a file.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum flashraw_correction_status {
    /// The file records none.
    FLASHRAW_CORRECTION_NOT_PRESENT = 0,
    /// Recorded, interpreted and confirmed on samples.
    FLASHRAW_CORRECTION_AVAILABLE = 1,
    /// Already part of the decoded image.
    FLASHRAW_CORRECTION_ALREADY_APPLIED = 2,
    /// Recorded in a form FlashRaw does not read.
    FLASHRAW_CORRECTION_UNSUPPORTED_LAYOUT = 3,
    /// Readable, but not confirmed: applied only with `FLASHRAW_LENS_EXPERIMENTAL`.
    FLASHRAW_CORRECTION_UNVALIDATED_MODEL = 4,
    /// Recorded but damaged or implausible.
    FLASHRAW_CORRECTION_INVALID_METADATA = 5,
}

/// What a file records about its lens (`flashraw_file_lens_info`). Set `size` first.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_lens_info {
    /// `sizeof(flashraw_lens_info)`.
    pub size: u32,
    /// `flashraw_lens_source`.
    pub source: i32,
    /// `flashraw_correction_status` of the distortion correction.
    pub distortion: i32,
    /// `flashraw_correction_status` of the chromatic aberration correction.
    pub chromatic_aberration: i32,
    /// `flashraw_correction_status` of the vignetting correction.
    pub vignetting: i32,
    /// Whether the camera corrected distortion in its own picture: 1 yes, 0 no, -1 not
    /// recorded.
    pub distortion_camera_setting: i32,
    /// The same for chromatic aberration.
    pub chromatic_aberration_camera_setting: i32,
    /// The same for vignetting.
    pub vignetting_camera_setting: i32,
}

/// What a decode's lens correction did (`flashraw_frame_lens_report`). Set `size` first.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_lens_report {
    /// `sizeof(flashraw_lens_report)`.
    pub size: u32,
    /// `FLASHRAW_LENS_*` flags of the corrections that were applied.
    pub applied: u32,
    /// `x, y, width, height` of the returned image (before orientation) in the corrected
    /// full-resolution coordinates of the active area.
    pub area: [i64; 4],
    /// Pixels of the image that the sensor did not record.
    pub invalid_pixels: u64,
}

/// Size of the first published layout of each versioned struct. Callers built against an
/// older header pass these sizes; the fields they do not know take their defaults.
pub(crate) trait Versioned: Copy {
    const MIN_SIZE: usize;
}
impl Versioned for flashraw_open_options {
    const MIN_SIZE: usize = 16;
}
impl Versioned for flashraw_decode_options {
    const MIN_SIZE: usize = 64;
}
impl Versioned for flashraw_lens_info {
    const MIN_SIZE: usize = 32;
}
impl Versioned for flashraw_lens_report {
    const MIN_SIZE: usize = 48;
}
impl Versioned for flashraw_preview_info {
    const MIN_SIZE: usize = 40;
}
impl Versioned for flashraw_decode_stats {
    const MIN_SIZE: usize = 120;
}

/// Largest `size` accepted (guards against garbage in the size field).
const MAX_STRUCT_SIZE: usize = 4096;

/// Read a size-versioned input struct: the first `min(size, sizeof(T))` bytes come from the
/// caller, the rest keep the values of `defaults`. A caller struct larger than ours (built
/// against a newer header) is accepted only if the fields we do not know are all zero.
///
/// # Safety
/// `p` must be NULL or point to a readable struct whose first field is a `uint32_t` size
/// that is no larger than the allocation.
pub(crate) unsafe fn read_versioned<T: Versioned>(p: *const T, defaults: T, what: &str) -> FfiResult<T> {
    if p.is_null() {
        return Ok(defaults);
    }
    // SAFETY: `p` is non-null and, per the contract, starts with a readable u32.
    let size = unsafe { (p as *const u32).read_unaligned() } as usize;
    let ours = std::mem::size_of::<T>();
    if !(T::MIN_SIZE..=MAX_STRUCT_SIZE).contains(&size) {
        return Err(FfiError::invalid(format!(
            "`{what}.size` is {size}; set it with the matching `_init()` function (expected {ours})"
        )));
    }
    // SAFETY: the caller guarantees `size` readable bytes at `p`.
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, size) };
    if size > ours && bytes[ours..].iter().any(|&b| b != 0) {
        return Err(FfiError::invalid(format!(
            "`{what}` sets fields unknown to this library version ({size} bytes, this version knows {ours})"
        )));
    }
    let mut out = defaults;
    let n = size.min(ours);
    // SAFETY: `out` is a valid `T` of `ours >= n` bytes; every versioned struct consists of
    // integer, float and raw pointer fields only (no bools, no references), so any byte
    // pattern is a valid value; pointers are only dereferenced after their length is checked.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), &mut out as *mut T as *mut u8, n) };
    Ok(out)
}

/// Write a size-versioned output struct: copies `min(size, sizeof(T))` bytes of `value`
/// after the size field (which is left as the caller set it).
///
/// # Safety
/// `p` must be NULL or point to a writable struct whose first field is a `uint32_t` size
/// that is no larger than the allocation.
pub(crate) unsafe fn write_versioned<T: Versioned>(p: *mut T, value: &T, what: &str) -> FfiResult<()> {
    if p.is_null() {
        return Err(FfiError::null(what));
    }
    // SAFETY: `p` is non-null and starts with a readable u32 per the contract.
    let size = unsafe { (p as *const u32).read_unaligned() } as usize;
    if !(T::MIN_SIZE..=MAX_STRUCT_SIZE).contains(&size) {
        return Err(FfiError::invalid(format!(
            "`{what}->size` is {size}; set it to `sizeof` before the call (expected {})",
            std::mem::size_of::<T>()
        )));
    }
    let n = size.min(std::mem::size_of::<T>());
    // SAFETY: `p` has at least `size >= n` writable bytes; `value` has `size_of::<T>() >= n`
    // readable bytes; both start with the 4-byte size field, which is skipped.
    unsafe {
        std::ptr::copy_nonoverlapping((value as *const T as *const u8).add(4), (p as *mut u8).add(4), n - 4);
    }
    Ok(())
}

pub(crate) fn backend_from(v: i32) -> FfiResult<Backend> {
    Ok(match v {
        0 => Backend::Auto,
        1 => Backend::Cpu,
        2 => Backend::CpuSimd,
        3 => Backend::Gpu,
        _ => return Err(FfiError::invalid(format!("unknown backend {v}"))),
    })
}

pub(crate) fn output_from(v: i32) -> FfiResult<OutputFormat> {
    Ok(match v {
        -1 => {
            return Err(FfiError::invalid(
                "`output` is not set (flashraw_output_format): choose what the decode produces".to_string(),
            ));
        }
        0 => OutputFormat::RawU16,
        1 => OutputFormat::RawF32,
        2 => OutputFormat::NormalizedF32,
        3 => OutputFormat::LinearRgbF32,
        4 => OutputFormat::Rgba8,
        5 => OutputFormat::Rgb16,
        6 => OutputFormat::LinearRgb16,
        7 => OutputFormat::LinearRgbF16,
        _ => return Err(FfiError::invalid(format!("unknown output format {v}"))),
    })
}

pub(crate) fn output_to(o: OutputFormat) -> i32 {
    match o.host_equivalent() {
        OutputFormat::RawU16 => 0,
        OutputFormat::RawF32 => 1,
        OutputFormat::NormalizedF32 => 2,
        OutputFormat::LinearRgbF32 => 3,
        OutputFormat::Rgba8 => 4,
        OutputFormat::Rgb16 => 5,
        OutputFormat::LinearRgb16 => 6,
        OutputFormat::LinearRgbF16 => 7,
        _ => -1,
    }
}

pub(crate) fn color_space_from(v: i32) -> FfiResult<ColorSpace> {
    Ok(match v {
        0 => ColorSpace::Srgb,
        1 => ColorSpace::DisplayP3,
        2 => ColorSpace::AdobeRgb,
        3 => ColorSpace::ProPhoto,
        4 => ColorSpace::Rec2020,
        _ => return Err(FfiError::invalid(format!("unknown color space {v}"))),
    })
}

pub(crate) fn color_space_to(c: ColorSpace) -> i32 {
    match c {
        ColorSpace::Srgb => 0,
        ColorSpace::DisplayP3 => 1,
        ColorSpace::AdobeRgb => 2,
        ColorSpace::ProPhoto => 3,
        ColorSpace::Rec2020 => 4,
        _ => 255,
    }
}

pub(crate) fn intent_from(v: i32) -> FfiResult<RenderingIntent> {
    Ok(match v {
        0 => RenderingIntent::Perceptual,
        1 => RenderingIntent::RelativeColorimetric,
        2 => RenderingIntent::Saturation,
        3 => RenderingIntent::AbsoluteColorimetric,
        _ => return Err(FfiError::invalid(format!("unknown rendering intent {v}"))),
    })
}

pub(crate) fn white_balance_from(v: i32) -> FfiResult<flashraw::WhiteBalanceMode> {
    Ok(match v {
        0 => flashraw::WhiteBalanceMode::AsShot,
        1 => flashraw::WhiteBalanceMode::Auto,
        2 => flashraw::WhiteBalanceMode::Daylight,
        _ => return Err(FfiError::invalid(format!("unknown white balance {v}"))),
    })
}

pub(crate) fn noise_reduction_from(v: i32) -> FfiResult<flashraw::NoiseReduction> {
    use flashraw::NoiseReduction as N;
    Ok(match v {
        0 => N::Auto,
        1 => N::Off,
        2 => N::Low,
        3 => N::Medium,
        4 => N::High,
        _ => return Err(FfiError::invalid(format!("unknown noise reduction {v}"))),
    })
}

pub(crate) fn lens_from(o: &flashraw_decode_options) -> FfiResult<Option<flashraw::lens::LensCorrectionOptions>> {
    use flashraw::lens::{LensCorrectionOptions, LensCrop, LensPolicy, Resampling};
    let flags = o.lens_correction;
    if flags == 0 {
        return Ok(None);
    }
    if flags > 15 {
        return Err(FfiError::invalid(format!("unknown lens_correction flags {flags}")));
    }
    let policy = match o.lens_policy {
        0 => LensPolicy::On,
        1 => LensPolicy::Camera,
        2 => LensPolicy::Off,
        v => return Err(FfiError::invalid(format!("unknown lens_policy {v}"))),
    };
    let crop = match o.lens_crop {
        0 => LensCrop::PreserveCanvas,
        1 => LensCrop::AutoCrop,
        2 => LensCrop::ExpandCanvas,
        v => return Err(FfiError::invalid(format!("unknown lens_crop {v}"))),
    };
    let resampling = match o.lens_resampling {
        0 => Resampling::Bicubic,
        1 => Resampling::Bilinear,
        2 => Resampling::Lanczos3,
        v => return Err(FfiError::invalid(format!("unknown lens_resampling {v}"))),
    };
    Ok(Some(LensCorrectionOptions {
        policy,
        distortion: flags & FLASHRAW_LENS_DISTORTION != 0,
        chromatic_aberration: flags & FLASHRAW_LENS_CHROMATIC_ABERRATION != 0,
        vignetting: flags & FLASHRAW_LENS_VIGNETTING != 0,
        allow_experimental: flags & FLASHRAW_LENS_EXPERIMENTAL != 0,
        crop,
        resampling,
        distortion_strength: o.lens_distortion_strength,
        chromatic_aberration_strength: o.lens_aberration_strength,
        vignetting_strength: o.lens_vignetting_strength,
    }))
}

pub(crate) fn lens_source_code(s: Option<flashraw::lens::LensSource>) -> i32 {
    use flashraw::lens::LensSource;
    match s {
        Some(LensSource::DngOpcodes) => 1,
        Some(LensSource::Sony) => 2,
        Some(LensSource::Panasonic) => 3,
        Some(LensSource::Olympus) => 4,
        Some(LensSource::Fujifilm) => 5,
        Some(LensSource::Nikon) => 6,
        Some(LensSource::Canon) => 7,
        _ => 0,
    }
}

pub(crate) fn correction_status_code(s: flashraw::lens::CorrectionStatus) -> i32 {
    use flashraw::lens::CorrectionStatus;
    match s {
        CorrectionStatus::Available => 1,
        CorrectionStatus::AlreadyApplied => 2,
        CorrectionStatus::UnsupportedLayout => 3,
        CorrectionStatus::UnvalidatedModel => 4,
        CorrectionStatus::InvalidMetadata => 5,
        _ => 0,
    }
}

pub(crate) fn tone_from(v: i32) -> FfiResult<flashraw::Tone> {
    Ok(match v {
        0 => flashraw::Tone::Linear,
        1 => flashraw::Tone::Standard,
        2 => flashraw::Tone::Auto,
        _ => return Err(FfiError::invalid(format!("unknown tone {v}"))),
    })
}

pub(crate) fn highlights_from(v: i32) -> FfiResult<flashraw::Highlights> {
    Ok(match v {
        0 => flashraw::Highlights::Clip,
        1 => flashraw::Highlights::Neutral,
        2 => flashraw::Highlights::Blend,
        3 => flashraw::Highlights::Reconstruct,
        4 => flashraw::Highlights::Auto,
        _ => return Err(FfiError::invalid(format!("unknown highlights {v}"))),
    })
}

pub(crate) fn demosaic_from(v: i32) -> FfiResult<Demosaic> {
    Ok(match v {
        0 => Demosaic::Bilinear,
        1 => Demosaic::HalfSize,
        2 => Demosaic::EdgeAware,
        3 => Demosaic::Ahd,
        4 => Demosaic::Auto,
        5 => Demosaic::Ppg,
        6 => Demosaic::Rcd,
        _ => return Err(FfiError::invalid(format!("unknown demosaic {v}"))),
    })
}

pub(crate) fn policy_from(v: i32) -> FfiResult<CorruptionPolicy> {
    Ok(match v {
        0 => CorruptionPolicy::Recover,
        1 => CorruptionPolicy::Strict,
        _ => return Err(FfiError::invalid(format!("unknown corruption policy {v}"))),
    })
}

pub(crate) fn cfa_color_to(c: CfaColor) -> u8 {
    c as u8
}

pub(crate) fn layout_to(l: SensorLayout) -> flashraw_sensor_layout {
    use flashraw_sensor_layout::*;
    match l {
        SensorLayout::Bayer => FLASHRAW_LAYOUT_BAYER,
        SensorLayout::XTrans => FLASHRAW_LAYOUT_XTRANS,
        SensorLayout::QuadBayer => FLASHRAW_LAYOUT_QUAD_BAYER,
        SensorLayout::OtherCfa => FLASHRAW_LAYOUT_OTHER_CFA,
        SensorLayout::Monochrome => FLASHRAW_LAYOUT_MONOCHROME,
        SensorLayout::Linear => FLASHRAW_LAYOUT_LINEAR,
        SensorLayout::Foveon => FLASHRAW_LAYOUT_FOVEON,
        _ => FLASHRAW_LAYOUT_UNKNOWN,
    }
}

pub(crate) fn encoding_to(e: PreviewEncoding) -> i32 {
    match e {
        PreviewEncoding::Jpeg => 0,
        PreviewEncoding::Rgb8 => 1,
        PreviewEncoding::Ycbcr422 => 2,
        PreviewEncoding::JpegXl => 3,
        PreviewEncoding::Heif => 4,
        _ => 255,
    }
}

pub(crate) fn kind_to(k: PreviewKind) -> i32 {
    match k {
        PreviewKind::Thumbnail => 0,
        PreviewKind::Preview => 1,
        PreviewKind::FullSize => 2,
        _ => 255,
    }
}

pub(crate) fn color_source_to(s: ColorSource) -> flashraw_color_source {
    use flashraw_color_source::*;
    match s {
        ColorSource::None => FLASHRAW_COLOR_SOURCE_NONE,
        ColorSource::File => FLASHRAW_COLOR_SOURCE_FILE,
        ColorSource::CameraDb => FLASHRAW_COLOR_SOURCE_CAMERA_DB,
        _ => FLASHRAW_COLOR_SOURCE_UNKNOWN,
    }
}

pub(crate) fn stage_to(s: Stage) -> Option<usize> {
    Some(match s {
        Stage::ContainerParse => 0,
        Stage::Metadata => 1,
        Stage::EntropyDecode => 2,
        Stage::Unpack => 3,
        Stage::Predictor => 4,
        Stage::Calibration => 5,
        Stage::Postprocess => 6,
        Stage::GpuUpload => 7,
        Stage::GpuCompute => 8,
        Stage::GpuDownload => 9,
        Stage::Preview => 10,
        Stage::GpuCompile => 11,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn versioned_sizes_match_first_layout() {
        // These are ABI: the v1 layouts. Growing a struct is allowed (append fields);
        // changing these numbers is not.
        // Grown since: camf and strict_camf.
        assert_eq!(flashraw_open_options::MIN_SIZE, 16);
        assert_eq!((std::mem::offset_of!(flashraw_open_options, camf), size_of::<flashraw_open_options>()), (16, 24));
        assert_eq!(flashraw_decode_options::MIN_SIZE, 64);
        // Grown since: exposure, black_point, white_point, preview_fallback (80 bytes), then
        // color_space, intent, black_point_compensation, highlights and the output profile
        // pointer and length (pointer-sized, so the total depends on the platform), then white_balance
        // and a reserved word, then the camera profile pointer and length, camera_profile_embedded
        // and noise_reduction, then the three white balance multipliers, then the cancel token pointer,
        // then the luma and chroma noise reduction strengths and the tone, then (after the old
        // layout's padding) apply_gain_table_map, then the lens correction fields.
        assert_eq!(std::mem::offset_of!(flashraw_decode_options, preview_fallback), 76);
        assert_eq!(std::mem::offset_of!(flashraw_decode_options, color_space), 80);
        // The layout up to `tone`, whose size older callers pass.
        let up_to_tone = ((112 + 5 * size_of::<usize>() + 12).next_multiple_of(std::mem::align_of::<usize>()) + 12)
            .next_multiple_of(std::mem::align_of::<usize>());
        // A new field must lie beyond it: those callers did not initialise its padding.
        assert!(std::mem::offset_of!(flashraw_decode_options, apply_gain_table_map) >= up_to_tone);
        // Then the lens correction fields, after the reserved word that ended that layout.
        assert_eq!(
            std::mem::offset_of!(flashraw_decode_options, lens_correction),
            std::mem::offset_of!(flashraw_decode_options, apply_gain_table_map) + 8
        );
        assert_eq!(
            size_of::<flashraw_decode_options>(),
            (std::mem::offset_of!(flashraw_decode_options, max_memory) + 8)
                .next_multiple_of(std::mem::align_of::<usize>())
        );
        assert_eq!(size_of::<flashraw_lens_info>(), flashraw_lens_info::MIN_SIZE);
        assert_eq!(size_of::<flashraw_lens_report>(), flashraw_lens_report::MIN_SIZE);
        assert_eq!(size_of::<flashraw_preview_info>(), flashraw_preview_info::MIN_SIZE);
        assert_eq!(size_of::<flashraw_decode_stats>(), flashraw_decode_stats::MIN_SIZE);
        assert_eq!(size_of::<flashraw_rect>(), 16);
        assert_eq!(size_of::<flashraw_cfa>(), 72);
        assert_eq!(size_of::<flashraw_black_level>(), 24);
        assert_eq!(size_of::<flashraw_color_matrix>(), 76);
    }
}
