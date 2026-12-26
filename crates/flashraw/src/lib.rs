//! # FlashRaw
//!
//! Fast, safe camera RAW decoding: DNG, CR2, CR3, NEF, ARW, RAF, RW2, ORF, PEF, X3F and more
//! (`flashraw supported` lists every format and the status of each compression mode). Of the 2,016
//! files in the raw.pixls.us corpus, 2,008 decode (99.6%); the other 8 are valid files in formats
//! that are not supported yet (Light L16, Casio CAM, JPEG-in-DNG, a few more).
//!
//! The crate parses the container with bounds-checked readers, reports metadata and embedded
//! previews without touching the sensor data, and decodes the sensor data in parallel into
//! sensor-domain samples ([`OutputFormat::RawU16`]) or developed RGB ([`OutputFormat::Rgba8`],
//! [`OutputFormat::Rgb16`], linear 16-bit, half and single-precision float). The same API is
//! available from the `flashraw` command line tool, WebAssembly (npm), Python and C.
//!
//! ## Quick start
//!
//! ```no_run
//! use flashraw::{Backend, DecodeOptions, FlashRaw, OutputFormat};
//!
//! # fn main() -> flashraw::Result<()> {
//! // Memory-maps the file and parses the headers; no sensor data is read yet.
//! let raw = FlashRaw::open_path("photo.NEF")?;
//! let meta = raw.metadata();
//! println!("{} {}x{}", meta.camera(), meta.width, meta.height);
//!
//! // The embedded JPEG preview, without decoding the sensor data:
//! if let Some(p) = raw.preview() {
//!     std::fs::write("preview.jpg", raw.preview_bytes(p)?)?;
//! }
//!
//! // Develop to 8-bit sRGB RGBA (orientation applied):
//! let frame = raw.decode(DecodeOptions { backend: Backend::Auto, ..DecodeOptions::new(OutputFormat::Rgba8) })?;
//! let rgba: &[u8] = frame.as_u8().expect("Rgba8 output is u8");
//! assert_eq!(rgba.len(), frame.width() as usize * frame.height() as usize * 4);
//! for w in frame.warnings() {
//!     eprintln!("warning: {w:?}"); // repaired corruption, preview fallback, ...
//! }
//! # Ok(()) }
//! ```
//!
//! Input that is not a RAW file is an error, never a panic:
//!
//! ```
//! use flashraw::FlashRaw;
//!
//! assert!(flashraw::supports(&[0u8; 64]).is_none());
//! assert!(FlashRaw::open(vec![0u8; 64]).is_err());
//! ```
//!
//! ## Untrusted files
//!
//! Open files from users with explicit [`Limits`] (`FlashRaw::open_with`, and
//! [`DecodeOptions::limits`]): the defaults allow 320 M samples (a 200 MP sensor) and 65,535
//! pixels per side, which still permits several GB of allocation. Truncated or corrupt sensor
//! data is zero-filled and reported in [`RawFrame::warnings`] unless
//! [`CorruptionPolicy::Strict`] is set. Limit `threads` in services. Memory-mapped input
//! (`FlashRaw::open_path`) can raise `SIGBUS` if another process truncates the file while it is
//! mapped; read the bytes yourself (`std::fs::read`, then [`FlashRaw::open`]) when that matters.
//!
//! ## Lens correction
//!
//! [`DecodeOptions::lens_correction`] corrects distortion, lateral chromatic aberration and
//! vignetting from the calibration the camera embedded in the file; no lens database is used,
//! and nothing is corrected unless asked. See the [`lens`] module.
//!
//! ## What the decode returns
//!
//! A [`RawFrame`] holds the samples ([`RawPixelData`]: u8, u16, f16 bits, f32 or a GPU buffer) and
//! the metadata needed to interpret them (CFA, black and white levels, white balance, colour
//! matrices, crops, orientation). Raw and linear outputs keep the sensor orientation
//! ([`RawFrame::orientation`]); only [`OutputFormat::Rgba8`] and [`OutputFormat::Rgb16`] apply it.
//! Do not assume 8-bit sensor data: raw samples are `u16` (or `f32` for floating-point DNG) and the
//! white level is in the metadata.
//!
//! ## Cargo features
//!
//! | Feature | Default | Effect |
//! |---|---|---|
//! | `rayon` | yes | Multithreaded decoding (native targets). |
//! | `simd` | yes | SIMD unpack kernels with runtime dispatch (SSSE3/SSE4.1 on x86-64, NEON on aarch64, SIMD128 on WebAssembly); scalar fallbacks are always built. |
//! | `mmap` | yes | [`FlashRaw::open_path`] memory-maps the file instead of reading it. |
//! | `icc` | yes | Arbitrary ICC output profiles ([`DecodeOptions::output_profile`]), pure Rust. The built-in colour spaces never need it. |
//! | `gpu` | no | wgpu compute backend (Vulkan, Metal, DX12, WebGPU): `Backend::Gpu`, GPU-resident outputs, the `gpu` module. Not built on docs.rs. |
//! | `jpegxl` | no | JPEG XL compressed DNG (needs Rust 1.88). |
//! | `serde` | no | `Serialize`/`Deserialize` for metadata and option types. |
//!
//! With `default-features = false` the crate is single-threaded and portable (`wasm32` included).
//!
//! ## Links
//!
//! * [Repository and guide](https://github.com/ybouane/flashraw): CLI, Python, JavaScript and C
//!   bindings, benchmarks, supported cameras.
//! * [Packages](https://github.com/ybouane/flashraw/blob/main/docs/packages.md): every crate, the npm
//!   and PyPI packages and the C library.
//! * [Formats](https://github.com/ybouane/flashraw/blob/main/docs/formats.md),
//!   [colour management](https://github.com/ybouane/flashraw/blob/main/docs/color-management.md),
//!   [GPU](https://github.com/ybouane/flashraw/blob/main/docs/gpu.md),
//!   [security policy](https://github.com/ybouane/flashraw/blob/main/SECURITY.md).
//!
//! The internal crates (`flashraw-core`, `-codecs`, `-formats`, `-camera-db`, `-gpu`) have no
//! semver guarantee of their own; depend on this crate.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod ahd;
mod bayer_alt;
mod ca;
mod camera_profile;
mod color;
mod gain_map;
// Noise reduction (`DecodeOptions::luma_noise_reduction`, `chroma_noise_reduction`); public for
// the GPU crate's equivalence tests, not part of the stable API.
#[doc(hidden)]
pub mod denoise;
mod edgeaware;
mod frame;
mod icc;
pub mod lens;
// GPU backend (see crate::gpu and docs/gpu.md).
#[cfg(feature = "gpu")]
pub mod gpu;
mod opcodes;
mod options;
// Host-side develop kernels, shared with the GPU crate's equivalence tests. Not part
// of the stable API.
mod fallback;
mod highlights;
#[doc(hidden)]
pub mod process;
mod source;
mod stagger;
mod tone;

pub use color::ColorSpace;
#[doc(hidden)]
pub use color::{CurveTables, OutputCurve};
pub use flashraw_core::{
    BlackLevel, CameraProfile, CancelToken, CfaColor, CfaPattern, ColorMatrices, ColorMatrix, ColorSource, Compression,
    CorruptReason, DataUnit, DecodeUnit, DecodeWarning, DngExtras, DngProfileInfo, EXTRA_CROP_SOURCE, EXTRA_IMAGE_SIZE,
    Error, ExposureInfo, FrameInfo, GainTableMap, GpsInfo, Illuminant, LensInfo, Limits, Orientation,
    OrientationMetadata, OrientationPolicy, OrientationSource, PreviewEncoding, PreviewInfo, PreviewKind, ProfileTable,
    RandomAccess, RawFormat, RawMetadata, Rect, Result, SampleFormat, SensorLayout, Stage, TableEncoding, Truncation,
    WhiteBalance, WhiteLevel,
};
pub use frame::{
    BackendReport, DecodeStatistics, FrameSource, OpcodeState, OpcodeStatus, RawFrame, RawPixelData, ToneHint,
};
pub use icc::{OutputProfile, RenderingIntent, icc_supported};
pub use options::{
    Backend, CorruptionPolicy, DecodeOptions, Demosaic, Highlights, NoiseReduction, OutputFormat, ParseOptionError,
    Tone, WhiteBalanceMode,
};
pub use source::Source;

pub use flashraw_formats::OpenOptions;

/// Sigma X3F (Foveon) specifics: the sensor planes as stored ([`FlashRaw::foveon_sensor`])
/// and the CAMF calibration block ([`FlashRaw::camf`]).
pub mod x3f {
    pub use flashraw_formats::sigma::{
        CamfDim, CamfDocument, CamfElement, CamfEntry, CamfKind, CamfMatrix, CamfMode, CamfValue, FoveonCoding,
        FoveonLayer, FoveonPlane, FoveonSamples, FoveonSensor, MAX_DIMENSIONS, camf_document, sensor,
    };
}

/// Low-level access for advanced users and tooling: the internal crates. Not covered
/// by semver guarantees; may change in any release.
#[doc(hidden)]
pub mod low_level {
    pub use flashraw_codecs as codecs;
    pub use flashraw_core as core;
    pub use flashraw_formats as formats;
}

use flashraw_core::{DecodeContext, PixelData, Profiler, RawDecoder, RawImage};

/// The standard tone of one decode ([`FlashRaw::standard_tone`]).
pub(crate) struct StandardTone<'a> {
    /// Brightness offset before the curve, stops.
    pub exposure: f64,
    /// The file's own tone curve, for files with a gain table map; else the standard one.
    pub curve: Option<&'a [[f32; 2]]>,
    pub gain: Option<&'a GainTableMap>,
}

impl StandardTone<'_> {
    /// The tone for output reached from linear sRGB by `out_from_srgb`.
    pub fn map(&self, out_from_srgb: &color::Mat) -> tone::ToneMap {
        match self.curve {
            Some(c) => tone::ToneMap::with_curve(c, self.exposure, out_from_srgb),
            None => tone::ToneMap::new(self.exposure, out_from_srgb),
        }
    }
}

/// An opened RAW file. Metadata and previews are available immediately; sensor
/// data is decoded on demand with [`FlashRaw::decode`].
pub struct FlashRaw<'a> {
    // Field order matters: `decoder` borrows from `source` and must be dropped first
    // (Rust drops fields in declaration order).
    decoder: Box<dyn RawDecoder + 'a>,
    source: Source<'a>,
    parse_ms: f64,
    /// Limits the file was opened with; they also bound embedded-preview decoding.
    limits: Limits,
    /// [`FlashRaw::exif_bytes`], built on first use.
    exif: std::sync::OnceLock<Option<Vec<u8>>>,
    /// How the file was opened.
    options: OpenOptions,
    /// [`FlashRaw::camf`], decoded once.
    camf: std::sync::OnceLock<Option<std::sync::Arc<x3f::CamfDocument>>>,
}

impl std::fmt::Debug for FlashRaw<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlashRaw").field("format", &self.format()).field("camera", &self.metadata().camera()).finish()
    }
}

impl<'a> FlashRaw<'a> {
    /// Open from any [`Source`]: `&[u8]` (zero copy), `Vec<u8>`, `Arc<[u8]>`, or an mmap.
    pub fn open(source: impl Into<Source<'a>>) -> Result<Self> {
        Self::open_with(source, Limits::default())
    }

    /// Open with explicit safety limits.
    pub fn open_with(source: impl Into<Source<'a>>, limits: Limits) -> Result<Self> {
        Self::open_with_options(source, OpenOptions::default().with_limits(limits))
    }

    /// Open with [`OpenOptions`]: limits and, for Sigma X3F files, how much of the CAMF
    /// calibration block to read. Opening reads what the develop needs of it (nothing with
    /// [`x3f::CamfMode::None`]); the whole block is decoded by [`FlashRaw::camf`], or with
    /// [`x3f::CamfMode::Full`] alongside the sensor planes by [`FlashRaw::foveon_sensor`].
    pub fn open_with_options(source: impl Into<Source<'a>>, options: OpenOptions) -> Result<Self> {
        let limits = options.limits;
        let source = source.into();
        let t0 = flashraw_core::profile::now_ms();
        let bytes: &[u8] = source.bytes();
        // SAFETY: `bytes` points into memory owned by `source` (a borrowed slice living
        // for 'a, or a Vec/Arc/Mmap whose heap data or mapping does not move when the
        // `Source` value moves). That memory is never mutated or freed while the decoder
        // exists: `source` is stored next to the decoder in `FlashRaw`, declared after
        // it so the decoder is dropped first, and no `&mut` access to `source` is ever
        // exposed. Extending the slice lifetime to 'a is therefore sound.
        let bytes: &'a [u8] = unsafe { std::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
        // Not part of whatever decode this thread may be in (see `flashraw_core::cancel`).
        let decoder = flashraw_core::cancel::scope(None, || flashraw_formats::open(bytes, &options))?;
        let parse_ms = flashraw_core::profile::now_ms() - t0;
        Ok(FlashRaw {
            decoder,
            source,
            parse_ms,
            limits,
            options,
            exif: std::sync::OnceLock::new(),
            camf: std::sync::OnceLock::new(),
        })
    }

    /// The sensor planes of a Sigma X3F file as stored: three layers at their own
    /// resolutions and sample types, without the autofocus repair, offsets, gains,
    /// replication or colour conversion of [`FlashRaw::decode`]. Lowest memory and fastest for
    /// applications with their own Foveon processing. With [`x3f::CamfMode::Full`] the whole
    /// CAMF block is decoded at the same time (then returned by [`FlashRaw::camf`]).
    ///
    /// # Errors
    /// [`Error::UnsupportedFormat`] for other formats.
    pub fn foveon_sensor(&self) -> Result<x3f::FoveonSensor> {
        let sensor = || flashraw_core::cancel::scope(None, || x3f::sensor(self.bytes(), &self.limits, true));
        if self.options.camf != x3f::CamfMode::Full || self.camf.get().is_some() {
            return sensor();
        }
        #[cfg(feature = "rayon")]
        let (planes, camf) = rayon::join(sensor, || self.camf());
        #[cfg(not(feature = "rayon"))]
        let (planes, camf) = (sensor(), self.camf());
        camf?;
        planes
    }

    /// The complete CAMF calibration block of a Sigma X3F file: every entry with its typed
    /// value, over one shared buffer. Decoded once, on the first call (or by
    /// [`FlashRaw::foveon_sensor`] with [`x3f::CamfMode::Full`]). `Ok(None)` for other formats, for files without the block and
    /// for a file opened with [`x3f::CamfMode::None`]. A damaged block gives what parses, with
    /// [`x3f::CamfDocument::warnings`], or an error when the file was opened with
    /// [`OpenOptions::strict_camf`].
    pub fn camf(&self) -> Result<Option<std::sync::Arc<x3f::CamfDocument>>> {
        if self.format() != RawFormat::X3f || self.options.camf == x3f::CamfMode::None {
            return Ok(None);
        }
        if let Some(c) = self.camf.get() {
            return Ok(c.clone());
        }
        // Cached for good, so it must not stop for the token of a decode it runs inside.
        let c = flashraw_core::cancel::scope(None, || x3f::camf_document(self.bytes(), self.options.strict_camf))?
            .map(std::sync::Arc::new);
        Ok(self.camf.get_or_init(|| c).clone())
    }

    /// Normalised metadata (no pixel decoding involved).
    pub fn metadata(&self) -> &RawMetadata {
        self.decoder.metadata()
    }

    /// Brightness offset in stops that [`Tone::Standard`] applies before its curve: the
    /// `BaselineExposure` of a DNG file (0 when the tag is absent), otherwise the offset the
    /// camera database measured for the camera model (or its make's default), otherwise 0.
    /// [`DecodeOptions::exposure`] adds to it.
    pub fn tone_exposure(&self) -> f64 {
        let m = self.metadata();
        if let Some(d) = m.dng.as_ref() {
            return d.baseline_exposure.unwrap_or(0.0);
        }
        let make = if m.canonical_make.is_empty() { &m.make } else { &m.canonical_make };
        let model = if m.canonical_model.is_empty() { &m.model } else { &m.canonical_model };
        flashraw_camera_db::exposure(make, model).map_or(0.0, f64::from)
    }

    /// The camera profile embedded in a DNG (forward matrices, hue/sat map, look table, tone
    /// curve), for [`DecodeOptions::camera_profile`]. `None` for files without profile data;
    /// the colour matrices every DNG carries do not make a profile. The colour matrices of
    /// the file are used when the profile has none.
    pub fn embedded_camera_profile(&self) -> Option<CameraProfile> {
        self.metadata().dng.as_ref().and_then(|d| d.camera_profile.clone())
    }

    /// Geometry and calibration of the sensor buffer (known before decoding).
    pub fn frame_info(&self) -> &FrameInfo {
        self.decoder.frame_info()
    }

    /// Container format of the file.
    pub fn format(&self) -> RawFormat {
        self.decoder.format()
    }

    /// The input bytes.
    pub fn bytes(&self) -> &[u8] {
        self.source.bytes()
    }

    /// Time spent parsing the container and metadata in `open`.
    pub fn parse_ms(&self) -> f64 {
        self.parse_ms
    }

    /// What this file supports (random access, tiles, previews, GPU unpack).
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            random_access: self.decoder.random_access(),
            units: self.decoder.units().len(),
            previews: self.metadata().previews.len(),
            gpu_unpack: self.decoder.packed_payload().is_some(),
            float: self.frame_info().sample_format == SampleFormat::F32,
        }
    }

    /// Independently decodable tiles/strips.
    pub fn units(&self) -> Vec<DecodeUnit> {
        self.decoder.units()
    }

    /// All embedded previews.
    pub fn previews(&self) -> &[PreviewInfo] {
        &self.metadata().previews
    }

    /// Largest embedded preview.
    pub fn preview(&self) -> Option<&PreviewInfo> {
        self.metadata().largest_preview()
    }

    /// Smallest embedded preview (thumbnail).
    pub fn thumbnail(&self) -> Option<&PreviewInfo> {
        self.metadata().smallest_preview()
    }

    /// Raw bytes of an embedded preview (e.g. a JPEG), zero-copy.
    pub fn preview_bytes(&self, p: &PreviewInfo) -> Result<&[u8]> {
        flashraw_core::bytes::slice_at(self.bytes(), p.offset as usize, p.length as usize)
    }

    /// The file's EXIF metadata as a standalone TIFF stream (`II*\0` or `MM\0*`, what a JPEG's APP1
    /// segment holds after `Exif\0\0`), for EXIF parsers that read tags [`metadata`](Self::metadata)
    /// does not. It holds IFD0 (without pointers to image data), the EXIF, GPS and interoperability
    /// directories and the maker note, which keeps its offset from the TIFF header so the vendor
    /// offsets inside it stay valid. `None` when the file has no EXIF (for example CRW).
    ///
    /// Built from the file on the first call (no sensor decoding), then cached. TIFF-based files
    /// and CR3 are rebuilt from their directories; other files (RAF, X3F) return the EXIF segment of
    /// their embedded JPEG preview as it is.
    pub fn exif_bytes(&self) -> Option<&[u8]> {
        self.exif
            .get_or_init(|| flashraw_formats::exif::exif(self.bytes(), self.format(), &self.metadata().previews))
            .as_deref()
    }

    /// What `Tone::Standard` does to a decode with `opts` to `enc` (`None` for other tones
    /// and for the linear and raw outputs): the one place that decides it, for the CPU and GPU
    /// paths.
    ///
    /// A file with a gain table map is rendered with it, and with the file's own tone curve
    /// (`ProfileToneCurve`) in place of the standard one: the map is made to go with it (and
    /// the baseline exposure offset that profile asks for).
    pub(crate) fn standard_tone<'s>(
        &'s self,
        opts: &'s DecodeOptions,
        enc: process::RgbEncoding,
    ) -> Option<StandardTone<'s>> {
        if opts.tone != Tone::Standard || !enc.oriented() {
            return None;
        }
        Some(self.file_tone(opts))
    }

    /// [`RawFrame::tone_hint`] of a decode with `opts`.
    pub(crate) fn tone_hint(&self, opts: &DecodeOptions) -> Option<ToneHint> {
        if !opts.output.is_linear_rgb()
            || opts.camera_profile.as_ref().is_some_and(|p| p.tone_curve.as_ref().is_some_and(|c| c.len() >= 2))
        {
            return None;
        }
        let tone = self.file_tone(opts);
        Some(ToneHint { exposure: tone.exposure, curve: tone::curve_points(tone.curve) })
    }

    /// The tone a display output of this file gets (see [`FlashRaw::standard_tone`]).
    fn file_tone<'s>(&'s self, opts: &'s DecodeOptions) -> StandardTone<'s> {
        let dng = self.metadata().dng.as_ref();
        let gain = opts
            .camera_profile
            .as_ref()
            .and_then(|p| p.gain_table_map.as_ref())
            .or_else(|| dng?.gain_table_map.as_ref());
        // A camera profile of the caller brings its own curve and offset (see the profile
        // render); `exposure` is then what the file itself asks for.
        let own =
            dng.and_then(|d| d.camera_profile.as_ref()).filter(|_| gain.is_some() && opts.camera_profile.is_none());
        let curve = own.and_then(|p| p.tone_curve.as_deref()).filter(|c| c.len() >= 2);
        let offset = own.filter(|_| curve.is_some()).map_or(0.0, |p| p.baseline_exposure_offset);
        StandardTone { exposure: self.tone_exposure() + offset, curve, gain }
    }

    /// The gain table map of a decode with `opts` to `enc`, placed on the developed frame: the
    /// crop `crop` of the window at `origin` of a frame with active area `active`. `Tone::Standard`
    /// applies it to the display outputs, [`DecodeOptions::apply_gain_table_map`] to the linear
    /// ones; both look it up at the same exposure.
    pub(crate) fn gain_placement(
        &self,
        opts: &DecodeOptions,
        enc: process::RgbEncoding,
        origin: (u32, u32),
        crop: Rect,
        active: Rect,
    ) -> Option<gain_map::GainPlacement> {
        let tone = match enc.oriented() {
            true => self.standard_tone(opts, enc)?,
            false if opts.apply_gain_table_map => self.file_tone(opts),
            false => return None,
        };
        let half = opts.demosaic == Demosaic::HalfSize;
        let step = if half { 2.0 } else { 1.0 };
        let first = ((origin.0 + crop.x) as f64 + step / 2.0, (origin.1 + crop.y) as f64 + step / 2.0);
        let width = if half { crop.width / 2 } else { crop.width };
        Some(gain_map::GainPlacement::new(tone.gain?, tone.exposure, active, first, step, width))
    }

    /// The file's XMP packet (UTF-8 XML), zero-copy: TIFF tag 700, the XMP box of a CR3, or the
    /// XMP segment of an embedded JPEG preview. `None` when the file has none.
    pub fn xmp_bytes(&self) -> Option<&[u8]> {
        flashraw_formats::exif::xmp(self.bytes(), self.format(), &self.metadata().previews)
    }

    /// Decode a JPEG or uncompressed RGB preview to 8-bit RGB. Orientation is not
    /// applied (see [`PreviewInfo::orientation`]).
    pub fn decode_preview_rgb(&self, p: &PreviewInfo) -> Result<PreviewImage> {
        let b = self.preview_bytes(p)?;
        match p.encoding {
            PreviewEncoding::Jpeg => {
                let d = flashraw_core::cancel::scope(None, || flashraw_codecs::jpeg::decode(b, &self.limits))?;
                let rgb = if d.components == 1 {
                    let mut rgb = Vec::with_capacity(d.data.len() * 3);
                    rgb.extend(d.data.iter().flat_map(|&v| [v, v, v]));
                    rgb
                } else {
                    d.data
                };
                Ok(PreviewImage { width: d.width as u32, height: d.height as u32, rgb })
            }
            PreviewEncoding::Rgb8 => Ok(PreviewImage { width: p.width, height: p.height, rgb: b.to_vec() }),
            e => Err(Error::NotAvailable(format!("preview encoding {e:?} cannot be decoded"))),
        }
    }

    /// Decode the sensor data.
    ///
    /// Sensor data this build cannot decode fails with [`Error::UnsupportedCompression`];
    /// with [`DecodeOptions::preview_fallback`], RGB outputs then return the embedded
    /// full-size preview instead (see [`FrameSource::Preview`]).
    pub fn decode(&self, opts: DecodeOptions) -> Result<RawFrame> {
        let mut opts = opts.resolved()?;
        opts.demosaic = opts.demosaic.resolve_for(self.decoder.frame_info().cfa.as_ref(), opts.noise_reduction);
        if opts.luma_noise_reduction.is_nan() || opts.chroma_noise_reduction.is_nan() {
            return Err(Error::InvalidArgument("noise reduction strengths must be numbers from 0 to 1".into()));
        }
        if opts.apply_gain_table_map && opts.output == OutputFormat::LinearRgb16 {
            return Err(Error::InvalidArgument(
                "apply_gain_table_map needs a float output (linear-rgb or linear-rgb-f16): gains above 1 would \
                 clip in linear-rgb16"
                    .into(),
            ));
        }
        if opts.demosaic.requires_bayer() && opts.output.is_rgb() && !process::is_bayer(self.decoder.frame_info()) {
            return Err(Error::InvalidArgument(format!(
                "the {} demosaic needs a Bayer sensor; this file's pattern is not one (use edge-aware, bilinear or auto)",
                opts.demosaic.name()
            )));
        }
        // One thread: run on the calling thread rather than on a one-worker pool, so the
        // decode keeps the caller's scheduling class (a lone pool worker may be placed on
        // an efficiency core).
        let decode = || {
            flashraw_core::cancel::scope(opts.cancel.as_ref(), || {
                flashraw_core::cancel::check()?;
                let r = match self.decode_inner(&opts) {
                    Err(e) if fallback::applies(&e, &opts) => fallback::preview_frame(self, &opts, e),
                    r => r,
                };
                // Work skipped after a cancel leaves a half-made result, and may even have
                // produced an unrelated error: either way the answer is Cancelled.
                flashraw_core::cancel::check()?;
                r
            })
        };
        if opts.threads == Some(1) {
            return flashraw_core::par::sequential(decode);
        }
        let pool = thread_pool(opts.threads);
        match pool {
            #[cfg(feature = "rayon")]
            Some(p) => p.install(decode),
            _ => decode(),
        }
    }

    /// Decode only `region` (sensor-buffer coordinates). Formats with tiles or
    /// row-addressable payloads decode only the data needed; others decode fully
    /// and crop (see [`FlashRaw::capabilities`]).
    pub fn decode_region(&self, region: Rect, mut opts: DecodeOptions) -> Result<RawFrame> {
        opts.region = Some(region);
        self.decode(opts)
    }

    /// A generous estimate of the memory in bytes that [`FlashRaw::decode`] with `opts` uses
    /// at its peak, beyond the file's own bytes: what [`Limits::max_memory`] is checked
    /// against. It follows measurements on 12 to 100 MP files, per sensor sample: 4 bytes for
    /// sensor data (10 in floating point), 15 to 23 for a developed image, more with lens correction (9),
    /// highlight reconstruction (7) and noise reduction (46). GPU driver memory is not
    /// counted.
    pub fn estimated_memory(&self, opts: &DecodeOptions) -> u64 {
        let info = self.decoder.frame_info();
        let samples = u64::from(info.width) * u64::from(info.height) * u64::from(info.cpp.max(1));
        let output = opts.output.host_equivalent();
        // Floating-point sensor data is held as such before it is converted.
        let float = info.sample_format == flashraw_core::SampleFormat::F32;
        let per_sample = match output {
            OutputFormat::RawU16 if !float => 4,
            OutputFormat::RawU16 | OutputFormat::RawF32 | OutputFormat::NormalizedF32 => 10,
            _ => {
                let develop = match output {
                    OutputFormat::Rgba8 => 15,
                    OutputFormat::Rgb16 | OutputFormat::LinearRgb16 | OutputFormat::LinearRgbF16 => 17,
                    _ => 23,
                };
                let lens = output.is_rgb() && lens::decode_plan(self, opts).is_some_and(|p| p.is_active());
                let denoise = opts.luma_noise_reduction > 0.0 || opts.chroma_noise_reduction > 0.0;
                let rebuild = opts.highlights == Highlights::Reconstruct;
                develop + 9 * u64::from(lens) + 46 * u64::from(denoise) + 7 * u64::from(rebuild)
            }
        };
        samples.saturating_mul(per_sample).saturating_add(8 << 20)
    }

    /// The size of the image a decode with `opts` returns, before orientation and before any
    /// canvas a lens correction adds.
    fn output_size(&self, opts: &DecodeOptions) -> (u32, u32) {
        let info = self.decoder.frame_info();
        let full = Rect::full(info.width, info.height);
        let output = opts.output.host_equivalent();
        let mut area = match opts.region {
            Some(r) => r.intersect(&full).unwrap_or(full),
            None if output.is_rgb() && opts.crop => info.crop,
            None => full,
        };
        if output.is_rgb() && opts.demosaic == Demosaic::HalfSize {
            (area.width, area.height) = (area.width.div_ceil(2), area.height.div_ceil(2));
        }
        (area.width, area.height)
    }

    /// Decode a single tile/strip by index (see [`FlashRaw::units`]).
    pub fn decode_tile(&self, index: usize, opts: DecodeOptions) -> Result<RawFrame> {
        let u = self.units();
        let unit = u
            .get(index)
            .ok_or_else(|| Error::InvalidArgument(format!("tile {index} out of range ({} tiles)", u.len())))?;
        self.decode_region(unit.rect, opts)
    }

    /// Decode `win` (sensor-buffer coordinates; the whole buffer or a region) and, for
    /// formats whose black level comes from masked (optical black) areas, measure it. Those
    /// areas usually lie outside a cropped window (e.g. the active area), so the decode then
    /// covers the window plus the masked areas and is cropped back afterwards: a region must
    /// normalise exactly like the same pixels of a full decode.
    pub(crate) fn decode_window(
        &self,
        ctx: &DecodeContext,
        win: Rect,
        profiler: &Profiler,
    ) -> Result<(RawImage, Option<flashraw_core::BlackLevel>)> {
        let info = self.decoder.frame_info();
        let full = Rect::full(info.width, info.height);
        let decode = |r: Rect| if r == full { self.decoder.decode(ctx) } else { self.decoder.decode_region(ctx, r) };
        if !info.black_from_masked || info.masked_areas.is_empty() {
            return Ok((decode(win)?, None));
        }
        let span = info.masked_areas.iter().fold(win, |a, m| {
            Rect::from_ltrb(a.x.min(m.x), a.y.min(m.y), a.right().max(m.right()), a.bottom().max(m.bottom()))
                .unwrap_or(a)
                .intersect(&full)
                .unwrap_or(a)
        });
        let img = decode(span)?;
        let black = profiler.time(Stage::Calibration, || process::black_from_masked_at(&img, info, (span.x, span.y)));
        let img =
            if span == win { img } else { img.crop(Rect::new(win.x - span.x, win.y - span.y, win.width, win.height))? };
        Ok((img, black))
    }

    /// What a decode with `opts` does with the file's DNG opcodes and lens calibration.
    pub(crate) fn corrections(&self, opts: &DecodeOptions) -> Result<Corrections> {
        self.corrections_or_describe(opts, false)
    }

    fn corrections_or_describe(&self, opts: &DecodeOptions, describe: bool) -> Result<Corrections> {
        let info = self.decoder.frame_info();
        let output = opts.output.host_equivalent();
        let plan = lens::decode_plan(self, opts);
        let blocked =
            info.cfa.and_then(|c| c.four_colour_order()).is_some() || stagger::of(self.metadata(), info).is_some();
        // Required warps that change nothing (identity warps are common) leave the decode on
        // its usual path; lens options take the corrected one for any DNG with lens opcodes.
        let active = plan.as_ref().is_some_and(|p| p.is_active());
        let asked_dng = opts.lens_correction.is_some()
            && plan.as_ref().is_some_and(|p| p.found.source == Some(lens::LensSource::DngOpcodes));
        let run = output.is_rgb() && !blocked && (active || asked_dng);
        // The entries of list 3 the plan takes care of.
        let used = plan
            .as_ref()
            .filter(|_| output.is_rgb() && !(blocked && active))
            .map(|p| p.used.as_slice())
            .unwrap_or_default();
        let mut lists = opcodes::Lists::of(info);
        if let Some(l) = &mut lists {
            l.resolve(&opcodes::Request {
                apply: opts.apply_opcodes,
                output,
                resident: opts.output.is_gpu_resident(),
                half_size: opts.demosaic == Demosaic::HalfSize,
                policy: opts.corruption_policy,
                lens: used,
                lens_runs: run,
                lens_requested: opts.lens_correction.is_some(),
                describe,
            })?;
        }
        let aberration = |p: &lens::Plan| p.found.source == Some(lens::LensSource::DngOpcodes) && p.aberration > 0.0;
        if opts.chromatic_aberration && run && plan.as_ref().is_some_and(aberration) {
            return Err(Error::InvalidArgument(
                "`chromatic_aberration` (estimated from the frame) would correct twice what a warp opcode of this \
                 file corrects; switch it off"
                    .into(),
            ));
        }
        Ok(Corrections { lists, plan, run, blocked })
    }

    /// The DNG opcodes of the file with what a developed decode with default settings does
    /// with each; empty for files without opcode lists. No pixels are decoded. A required
    /// opcode that makes such a decode fail is listed as [`OpcodeState::Pending`] with the
    /// reason.
    pub fn opcodes(&self) -> Vec<OpcodeStatus> {
        let mut opts = DecodeOptions::new(OutputFormat::Rgba8);
        opts.demosaic = opts.demosaic.resolve_for(self.frame_info().cfa.as_ref(), opts.noise_reduction);
        match self.corrections_or_describe(&opts, true) {
            Ok(c) => c.lists.map(|l| l.into_status()).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    fn decode_inner(&self, opts: &DecodeOptions) -> Result<RawFrame> {
        let t0 = flashraw_core::profile::now_ms();
        let profiler = Profiler::new();
        profiler.record(Stage::ContainerParse, self.parse_ms);
        let info = self.decoder.frame_info();
        let simd_level = flashraw_core::simd::kernel_level();
        let use_simd = !matches!(opts.backend, Backend::Cpu) && cfg!(feature = "simd");
        let threads = flashraw_core::par::threads();
        let levels = process::Levels::new(opts.exposure, opts.black_point, opts.white_point)?;
        // Limits on the result and on memory, before anything is allocated.
        let (out_width, out_height) = self.output_size(opts);
        opts.limits.check_output(out_width, out_height)?;
        if let Some(max) = opts.limits.max_memory {
            let needed = self.estimated_memory(opts);
            if needed > max {
                return Err(Error::LimitExceeded(format!(
                    "this decode may need {needed} bytes of memory, over the limit of {max}"
                )));
            }
        }
        if opts.backend == Backend::Gpu {
            // The context's own error says why: no adapter, or a device that was lost.
            #[cfg(feature = "gpu")]
            gpu::context()?;
            #[cfg(not(feature = "gpu"))]
            return Err(Error::GpuUnavailable("FlashRaw was built without the `gpu` feature".into()));
        }
        // Colour management of the RGB outputs (sRGB unless requested otherwise).
        let output = match opts.output.rgb_encoding() {
            Some(_) => Some(icc::OutputSetup::resolve(opts)?),
            None => None,
        };
        // ---- GPU backend hook (crate::gpu): GPU/Auto selection and GPU-resident outputs ----
        #[cfg(feature = "gpu")]
        let gpu_fallback = match gpu::decode(self, opts, t0, &profiler)? {
            gpu::Ran::Gpu(frame) => return Ok(*frame),
            gpu::Ran::Cpu { fallback } => fallback,
        };
        #[cfg(not(feature = "gpu"))]
        let gpu_fallback: Option<String> = None;
        if opts.output.is_gpu_resident() {
            return Err(Error::GpuUnavailable(format!(
                "{:?} requires the `gpu` feature and a GPU backend",
                opts.output
            )));
        }
        // ---- end GPU hook ----
        let ctx = decode_context(opts, &profiler, threads > 1, use_simd);
        let full = Rect::full(info.width, info.height);
        let region = match opts.region {
            Some(r) => {
                Some(r.intersect(&full).ok_or_else(|| Error::InvalidArgument(format!("region {r} outside {full}")))?)
            }
            None => None,
        };
        // The DNG opcodes and the lens correction: a required opcode that cannot be applied
        // fails here, before anything is decoded. A corrected develop reads the whole frame,
        // whatever region is asked for.
        let Corrections { mut lists, plan: lens_plan, run: lens_run, blocked: lens_blocked } =
            self.corrections(opts)?;
        // Reported when asked for, or when the file's warps ran.
        let mut lens_report =
            lens_plan.as_ref().filter(|_| opts.lens_correction.is_some() || lens_run).map(|p| p.report());
        let corrected = lens_plan.as_ref().filter(|_| lens_run);
        if let Some(report) = lens_report.as_mut().filter(|_| corrected.is_none()) {
            (report.distortion, report.chromatic_aberration, report.vignetting) = (false, false, false);
            if lens_blocked {
                report.notes.push("lens correction does not cover four-colour and staggered sensors".to_string());
            }
        }
        let read = region.filter(|_| corrected.is_none());
        let (mut img, measured) = self.decode_window(&ctx, read.unwrap_or(full), &profiler)?;
        let origin = read.map(|r| (r.x, r.y)).unwrap_or((0, 0));
        if let Some(l) = &mut lists {
            profiler.time(Stage::Calibration, || l.apply_list1(&mut img, info, origin, ctx.parallel));
        }
        let frame_rect = Rect::new(origin.0, origin.1, img.width, img.height);
        let translate = |r: Rect| -> Rect {
            r.intersect(&frame_rect)
                .map(|i| Rect::new(i.x - origin.0, i.y - origin.1, i.width, i.height))
                .unwrap_or_default()
        };
        let black = measured.unwrap_or_else(|| info.black_level.clone());
        let decode_backend = format!(
            "CPU {} x{} thread{}",
            if use_simd { simd_level.name() } else { "scalar" },
            threads,
            if threads == 1 { "" } else { "s" }
        );
        let mut postprocess = None;
        let mut frame_info_for_post = info.clone();
        frame_info_for_post.black_level = black.clone();
        let mut float_scaled: Option<f32> = None;
        let mut white_balance_ignored: Option<&'static str> = None;
        let (width, height, cpp, data) = match opts.output {
            OutputFormat::RawU16 => match img.data {
                PixelData::U16(v) => (img.width, img.height, img.cpp, RawPixelData::U16(v)),
                PixelData::F32(v) => {
                    let (v, scale) = float_to_u16(&v, info.white_level.max(), img.float_max);
                    if scale != 1.0 {
                        float_scaled = Some(scale);
                    }
                    (img.width, img.height, img.cpp, RawPixelData::U16(v))
                }
            },
            OutputFormat::RawF32 => {
                let v = match img.data {
                    PixelData::U16(v) => v.into_iter().map(|x| x as f32).collect(),
                    PixelData::F32(v) => v,
                };
                (img.width, img.height, img.cpp, RawPixelData::F32(v))
            }
            OutputFormat::NormalizedF32 => {
                postprocess = Some(format!("CPU x{threads}"));
                let mut v = profiler
                    .time(Stage::Postprocess, || process::normalize(&img, &frame_info_for_post, origin, ctx.parallel));
                if let Some(l) = &mut lists {
                    profiler.time(Stage::Postprocess, || {
                        l.apply_list2(&mut v, img.width, img.cpp, &frame_info_for_post, origin, ctx.parallel)
                    });
                }
                (img.width, img.height, img.cpp, RawPixelData::F32(v))
            }
            // GPU-resident outputs are handled (or rejected) by the GPU hook above.
            OutputFormat::GpuRawU16
            | OutputFormat::GpuNormalizedF32
            | OutputFormat::GpuLinearRgbF32
            | OutputFormat::GpuRgba8 => {
                return Err(Error::GpuUnavailable("GPU-resident outputs need the GPU backend".into()));
            }
            OutputFormat::LinearRgbF32
            | OutputFormat::Rgba8
            | OutputFormat::Rgb16
            | OutputFormat::LinearRgb16
            | OutputFormat::LinearRgbF16 => {
                postprocess = Some(format!("CPU x{threads}"));
                let enc = opts.output.rgb_encoding().expect("RGB output");
                let crop = if opts.crop { translate(info.crop) } else { Rect::full(img.width, img.height) };
                let crop = if crop.is_empty() { Rect::full(img.width, img.height) } else { crop };
                // A corrected region is cut from the corrected whole.
                let crop = match region.filter(|_| corrected.is_some()) {
                    Some(r) => crop.intersect(&r).ok_or_else(|| {
                        Error::InvalidArgument(format!("region {r} lies outside the image area {crop}"))
                    })?,
                    None => crop,
                };
                // Where the area lies in the active area, for a decode that does not take the
                // corrected develop.
                if let Some(report) = lens_report.as_mut().filter(|_| corrected.is_none()) {
                    let a = translate(info.active_area);
                    report.area = [
                        i64::from(crop.x) - i64::from(a.x),
                        i64::from(crop.y) - i64::from(a.y),
                        i64::from(crop.width),
                        i64::from(crop.height),
                    ];
                }
                let setup = output.as_ref().expect("RGB output resolved");
                let lut = setup.lut();
                if lut.is_some() && !enc.oriented() {
                    return Err(Error::InvalidArgument(
                        "an output profile with lookup tables applies to the display outputs (rgba8, rgb16); \
                         the linear outputs have no device encoding"
                            .into(),
                    ));
                }
                let mut params = setup.apply(process::DevelopParams::new(&frame_info_for_post, opts.demosaic, crop));
                params.levels = levels;
                params.highlights = opts.highlights;
                params.noise = opts.noise_reduction;
                if opts.chromatic_aberration {
                    ca::correct_image(&mut img, &frame_info_for_post, origin);
                }
                if let Some(m) = opts.white_balance_multipliers {
                    if !m.iter().all(|v| v.is_finite() && *v > 0.0) {
                        return Err(Error::InvalidArgument(
                            "white_balance_multipliers must be positive and finite".into(),
                        ));
                    }
                    match process::explicit_white_balance(&frame_info_for_post, m) {
                        Some(wb) => (params.wb, params.dm_wb) = (wb, wb),
                        None => white_balance_ignored = process::wb_fixed(&frame_info_for_post),
                    }
                } else if opts.white_balance == WhiteBalanceMode::Daylight {
                    match process::daylight_white_balance(&frame_info_for_post) {
                        Some(wb) => (params.wb, params.dm_wb) = (wb, wb),
                        None => {
                            white_balance_ignored =
                                process::wb_fixed(&frame_info_for_post).or(Some("the file has no usable colour matrix"))
                        }
                    }
                } else if opts.white_balance == WhiteBalanceMode::Auto {
                    match process::auto_white_balance(&img, &frame_info_for_post, origin, params.wb) {
                        Some(wb) => (params.wb, params.dm_wb) = (wb, wb),
                        None => white_balance_ignored = Some(process::auto_wb_unavailable(&frame_info_for_post)),
                    }
                }
                if opts.highlights == Highlights::Reconstruct {
                    params.rebuild_highlights(&img, &frame_info_for_post, origin);
                }
                // A camera profile replaces the colour conversion: the develop pass delivers
                // balanced camera RGB and the profile turns it into the output space.
                // The standard tone, and the gain table map (a DNG's local tone mapping), which is
                // applied to linear values by position.
                let standard = self.standard_tone(opts, enc);
                let gain = self.gain_placement(opts, enc, origin, crop, frame_info_for_post.active_area);
                let profile_render = match &opts.camera_profile {
                    Some(cp) => {
                        if params.cam4_to_rgb.is_some() {
                            return Err(Error::InvalidArgument(
                                "camera profiles apply to three-colour sensors; this file has four colour channels"
                                    .into(),
                            ));
                        }
                        let neutral = [0, 1, 2].map(|i| 1.0 / params.wb[i].max(1e-6) as f64);
                        let r = camera_profile::ProfileRender::new(
                            cp,
                            &frame_info_for_post.color_matrices.color,
                            neutral,
                            &setup.matrix_from_srgb(),
                        )?;
                        params.cam_to_rgb = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                        params.levels = None;
                        Some(r)
                    }
                    None => None,
                };
                // The tone of the display outputs, unless the camera profile brings its own curve.
                if let Some(t) =
                    standard.as_ref().filter(|_| !profile_render.as_ref().is_some_and(|r| r.has_tone_curve()))
                {
                    params.tone = Some(std::sync::Arc::new(t.map(&setup.matrix_from_srgb())));
                }
                let staged = lists.as_ref().is_some_and(|l| l.has_pixel_ops(1) || l.has_pixel_ops(2));
                // Staggered lattices (SuperCCD) develop to linear RGB in the stored grid, then
                // are resampled to square pixels before encoding; so do profiles with lookup
                // tables, which convert the linear image before quantising.
                let stagger = stagger::of(self.metadata(), info);
                let denoise = opts.luma_noise_reduction > 0.0 || opts.chroma_noise_reduction > 0.0;
                let float_pass = stagger.is_some() || lut.is_some() || profile_render.is_some() || denoise;
                // The gain pass of a file's gain map (a camera profile applies its own, in
                // `apply_image`): fused into the develop, or on the linear image of the float
                // passes. It applies the levels, after the gain.
                let gain_rows = gain
                    .as_ref()
                    .filter(|_| profile_render.is_none())
                    .map(|g| std::sync::Arc::new(process::GainRows::new(g.clone(), &setup.matrix_from_srgb(), levels)));
                if gain_rows.is_some() {
                    params.levels = None;
                    if !float_pass {
                        params.gain = gain_rows.clone();
                    }
                }
                let dev_enc = if float_pass { process::RgbEncoding::LinearF32 } else { enc };
                let developed = profiler.time(Stage::Postprocess, || match corrected {
                    Some(plan) => {
                        let (w, h, c, data, report) = lens::pipeline::develop(
                            plan,
                            lists.as_ref(),
                            &img,
                            &frame_info_for_post,
                            &params,
                            dev_enc,
                            ctx.parallel,
                            &opts.limits,
                        )?;
                        lens_report = Some(report);
                        Ok((w, h, c, data))
                    }
                    None => match lists.as_mut().filter(|_| staged) {
                        Some(l) => l.develop(&img, &frame_info_for_post, origin, &params, dev_enc, ctx.parallel),
                        None => {
                            process::develop_encoded(&img, &frame_info_for_post, origin, &params, dev_enc, ctx.parallel)
                        }
                    },
                })?;
                let developed = match (developed, &profile_render) {
                    ((w, h, c, RawPixelData::F32(rgb)), Some(pr)) => {
                        let mut d = process::Developed { width: w, height: h, rgb };
                        // With its own tone curve no later tone applies the baseline exposure
                        // the gain map is made for.
                        let g = gain.as_ref().map(|g| (g, pr.has_tone_curve()));
                        profiler.time(Stage::Postprocess, || pr.apply_image(&mut d, levels, g, ctx.parallel));
                        (w, h, c, RawPixelData::F32(d.rgb))
                    }
                    (d, _) => d,
                };
                let developed = match developed {
                    (w, h, c, RawPixelData::F32(rgb)) if denoise => {
                        let mut d = process::Developed { width: w, height: h, rgb };
                        profiler.time(Stage::Postprocess, || {
                            denoise::apply(&mut d, opts.luma_noise_reduction, opts.chroma_noise_reduction, ctx.parallel)
                        })?;
                        (w, h, c, RawPixelData::F32(d.rgb))
                    }
                    d => d,
                };
                let developed = match (developed, &gain_rows) {
                    ((w, h, c, RawPixelData::F32(rgb)), Some(g)) if float_pass => {
                        let mut d = process::Developed { width: w, height: h, rgb };
                        profiler.time(Stage::Postprocess, || g.apply_image(&mut d, ctx.parallel));
                        (w, h, c, RawPixelData::F32(d.rgb))
                    }
                    (d, _) => d,
                };
                let finish = |d: process::Developed| -> Result<(u32, u32, u32, RawPixelData)> {
                    match lut {
                        #[cfg(feature = "icc")]
                        Some(l) => {
                            let mut d = d;
                            if let Some(t) = params.tone.as_deref() {
                                t.apply_image(&mut d, ctx.parallel);
                            }
                            l.apply(&mut d, ctx.parallel)?;
                            Ok(process::encode_device(d, enc, info.orientation, ctx.parallel))
                        }
                        #[cfg(not(feature = "icc"))]
                        Some(_) => unreachable!("profiles with lookup tables need the `icc` feature"),
                        None => Ok(process::encode_image(
                            d,
                            enc,
                            &params.curve,
                            params.tone.as_deref(),
                            info.orientation,
                            ctx.parallel,
                        )),
                    }
                };
                match (stagger, developed) {
                    (Some(mut st), (w, h, _, RawPixelData::F32(rgb))) => profiler.time(Stage::Postprocess, || {
                        st.offset = opts.demosaic != Demosaic::HalfSize;
                        let d = process::Developed { width: w, height: h, rgb };
                        let win = Rect::new(crop.x + origin.0, crop.y + origin.1, crop.width, crop.height);
                        finish(st.resample(&d, win, ctx.parallel))
                    })?,
                    (None, (w, h, _, RawPixelData::F32(rgb)))
                        if lut.is_some() || profile_render.is_some() || denoise =>
                    {
                        profiler.time(Stage::Postprocess, || finish(process::Developed { width: w, height: h, rgb }))?
                    }
                    (_, r) => r,
                }
            }
        };
        let raw_output =
            matches!(opts.output, OutputFormat::RawU16 | OutputFormat::RawF32 | OutputFormat::NormalizedF32);
        let total = flashraw_core::profile::now_ms() - t0 + self.parse_ms;
        let output_bytes = data.byte_len() as u64;
        let stats = DecodeStatistics {
            backend: BackendReport {
                decode: decode_backend,
                postprocess,
                simd: if use_simd { simd_level.name().to_string() } else { "scalar".into() },
                threads,
                gpu_adapter: None,
                gpu_fallback,
            },
            stages: profiler.stages(),
            total_ms: total,
            input_bytes: self.bytes().len() as u64,
            output_bytes,
            opcodes: lists.as_ref().map(|l| l.notes()).unwrap_or_default(),
        };
        Ok(RawFrame {
            width,
            height,
            cpp,
            active_area: if raw_output { translate(info.active_area) } else { Rect::full(width, height) },
            crop: if raw_output { translate(info.crop) } else { Rect::full(width, height) },
            origin: region.map(|r| (r.x, r.y)).unwrap_or((0, 0)),
            data,
            output: opts.output,
            bits_per_sample: info.bits_per_sample,
            cfa: if raw_output { info.cfa } else { None },
            sensor_layout: if raw_output { info.layout } else { SensorLayout::Linear },
            masked_areas: if raw_output {
                info.masked_areas.iter().map(|r| translate(*r)).filter(|r| !r.is_empty()).collect()
            } else {
                vec![]
            },
            black_level: match float_scaled {
                Some(m) => BlackLevel { values: black.values.iter().map(|v| (v * m).trunc()).collect(), ..black },
                None => black,
            },
            white_level: match float_scaled {
                Some(_) => WhiteLevel::uniform(FLOAT_TARGET as u32),
                None => info.white_level.clone(),
            },
            white_balance: info.white_balance,
            white_balance_applied: info.white_balance_applied,
            white_balance_ignored,
            color_matrices: info.color_matrices.clone(),
            orientation: if opts.output.applies_orientation() { Orientation::Normal } else { info.orientation },
            metadata: self.metadata().clone(),
            stats,
            warnings: ctx.take_warnings(),
            source: FrameSource::Sensor,
            opcodes: lists.map(|l| l.into_status()).unwrap_or_default(),
            color_space: output.as_ref().map_or(ColorSpace::Srgb, |o| o.color_space),
            icc: output.as_ref().and_then(|o| o.profile_for(opts.output)),
            tone_hint: self.tone_hint(opts),
            lens_correction: lens_report,
        })
    }

    /// Decode and return the internal raw image without building a [`RawFrame`] (used by
    /// benchmarks). Not part of the stable API; use [`FlashRaw::decode`].
    #[doc(hidden)]
    pub fn decode_raw_image(&self, opts: &DecodeOptions) -> Result<RawImage> {
        let profiler = Profiler::new();
        let ctx =
            decode_context(opts, &profiler, flashraw_core::par::threads() > 1, !matches!(opts.backend, Backend::Cpu));
        self.decoder.decode(&ctx)
    }
}

/// The decoder context for `opts`.
pub(crate) fn decode_context<'p>(
    opts: &DecodeOptions,
    profiler: &'p Profiler,
    parallel: bool,
    simd: bool,
) -> DecodeContext<'p> {
    let mut ctx = DecodeContext::new(profiler);
    ctx.limits = opts.limits;
    ctx.parallel = parallel;
    ctx.simd = simd;
    ctx.recover = opts.corruption_policy == CorruptionPolicy::Recover;
    ctx
}

impl FlashRaw<'static> {
    /// Open a file from disk (memory-mapped when the `mmap` feature is enabled).
    pub fn open_path(path: impl AsRef<std::path::Path>) -> Result<Self> {
        Self::open_path_with_options(path, OpenOptions::default())
    }

    /// [`FlashRaw::open_path`] with [`OpenOptions`] (limits, X3F calibration reading).
    pub fn open_path_with_options(path: impl AsRef<std::path::Path>, options: OpenOptions) -> Result<Self> {
        #[cfg(feature = "mmap")]
        {
            let f = std::fs::File::open(path.as_ref())?;
            // SAFETY: the file is mapped read-only. As with every mmap-based reader, a
            // concurrent truncation by another process could fault; FlashRaw never
            // writes through the mapping and all parsing is bounds-checked against the
            // length captured at map time.
            let m = unsafe { memmap2::Mmap::map(&f)? };
            Self::open_with_options(m, options)
        }
        #[cfg(not(feature = "mmap"))]
        {
            Self::open_with_options(std::fs::read(path.as_ref())?, options)
        }
    }

    /// Read everything from `reader` and open it.
    pub fn from_reader(mut reader: impl std::io::Read) -> Result<Self> {
        let mut v = Vec::new();
        reader.read_to_end(&mut v)?;
        Self::open(v)
    }
}

const FLOAT_TARGET: f32 = 16383.0;

/// Convert floating-point samples to u16 (for integer output): if the larger of the white level and the data maximum lies
/// outside [4096, 32767], samples are scaled so that maximum maps to 16383; values
/// are clamped at 0 and truncated. Returns the samples and the scale applied.
fn float_to_u16(v: &[f32], white: u32, known_max: Option<f32>) -> (Vec<u16>, f32) {
    const CHUNK: usize = 1 << 16;
    // Largest non-negative, non-NaN sample: measured by the decoder when it could, else
    // one parallel pass.
    let data_max = match known_max {
        Some(m) => m,
        None => {
            let chunks: Vec<&[f32]> = v.chunks(CHUNK).collect();
            let bits = flashraw_core::par::map(chunks, true, flashraw_core::max_nonneg_bits).into_iter().max();
            f32::from_bits(bits.unwrap_or(0))
        }
    };
    let tmax = (white.max(1) as f32).max(data_max).max(1.0);
    let scale = if !(4096.0..=32767.0).contains(&tmax) { FLOAT_TARGET / tmax } else { 1.0 };
    let mut out = flashraw_core::alloc_zeroed::<u16>(v.len()).unwrap_or_else(|_| vec![0; v.len()]);
    // Memory-bound: a few workers saturate bandwidth (see par::memory_bound_workers).
    let workers = flashraw_core::par::memory_bound_workers();
    flashraw_core::par::for_each_row_chunk_bounded(&mut out, CHUNK, workers, true, |first, o| {
        let src = &v[first * CHUNK..first * CHUNK + o.len()];
        for (d, &x) in o.iter_mut().zip(src) {
            *d = (x.max(0.0) * scale) as u16;
        }
    });
    (out, scale)
}

/// File capabilities.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Capabilities {
    /// How the payload can be accessed independently.
    pub random_access: RandomAccess,
    /// Number of independently decodable units.
    pub units: usize,
    /// Number of embedded previews.
    pub previews: usize,
    /// The payload is uniformly bit-packed and can be unpacked on the GPU.
    pub gpu_unpack: bool,
    /// The sensor data is floating-point (e.g. floating-point DNG).
    pub float: bool,
}

/// A decoded embedded preview ([`FlashRaw::decode_preview_rgb`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PreviewImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Interleaved 8-bit RGB, `width * height * 3` bytes, row-major.
    pub rgb: Vec<u8>,
}

/// Cheap check whether bytes look like a supported RAW file.
///
/// `None` for a finished picture in a TIFF container (an export from an editor, say), even when it
/// still names its camera, and for BigTIFF.
pub fn supports(data: &[u8]) -> Option<RawFormat> {
    flashraw_formats::detect(data)
}

/// Metadata only (no sensor decoding).
pub fn read_metadata(data: &[u8]) -> Result<RawMetadata> {
    Ok(FlashRaw::open(data)?.metadata().clone())
}

/// Whether a GPU backend is compiled in and an adapter is available.
pub fn gpu_available() -> bool {
    #[cfg(feature = "gpu")]
    {
        flashraw_gpu::available()
    }
    #[cfg(not(feature = "gpu"))]
    {
        false
    }
}

/// Largest worker count a `threads: Some(n)` request builds; larger values are clamped.
#[cfg(feature = "rayon")]
const MAX_POOL_THREADS: usize = 256;
/// Number of distinct pool sizes kept alive; the oldest is dropped (its threads exit once
/// no decode is using it) when a new size is requested beyond this.
#[cfg(feature = "rayon")]
const MAX_CACHED_POOLS: usize = 8;

/// The opcodes and lens plan of one decode.
pub(crate) struct Corrections {
    pub lists: Option<opcodes::Lists>,
    pub plan: Option<lens::Plan>,
    /// Whether `plan` takes the corrected develop.
    pub run: bool,
    /// The sensor layout takes no lens correction.
    pub blocked: bool,
}

#[cfg(feature = "rayon")]
fn thread_pool(threads: Option<usize>) -> Option<std::sync::Arc<rayon::ThreadPool>> {
    use std::sync::{Arc, Mutex, OnceLock};
    let n = threads?.min(MAX_POOL_THREADS);
    if n == 0 {
        return None;
    }
    // Insertion-ordered, so eviction is first in, first out.
    type Pools = Vec<(usize, Arc<rayon::ThreadPool>)>;
    static POOLS: OnceLock<Mutex<Pools>> = OnceLock::new();
    let mut pools = POOLS.get_or_init(Default::default).lock().ok()?;
    if let Some((_, p)) = pools.iter().find(|(k, _)| *k == n) {
        return Some(p.clone());
    }
    // A pool that cannot be built (thread limits) falls back to the global pool.
    let p =
        Arc::new(rayon::ThreadPoolBuilder::new().num_threads(n).start_handler(|_| raise_worker_qos()).build().ok()?);
    if pools.len() >= MAX_CACHED_POOLS {
        pools.remove(0);
    }
    pools.push((n, p.clone()));
    Some(p)
}

/// Give a pool worker the scheduling class of interactive work on Apple platforms
/// (`QOS_CLASS_USER_INITIATED`), so it is scheduled like the thread that asked for the
/// decode rather than as background work on efficiency cores.
#[cfg(feature = "rayon")]
fn raise_worker_qos() {
    #[cfg(target_vendor = "apple")]
    {
        const QOS_CLASS_USER_INITIATED: u32 = 0x19;
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        // SAFETY: the call only changes the scheduling class of the calling thread; it takes
        // plain integers and has no memory-safety preconditions. Failure leaves the default.
        unsafe {
            pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
        }
    }
}

#[cfg(not(feature = "rayon"))]
fn thread_pool(_threads: Option<usize>) -> Option<()> {
    None
}
