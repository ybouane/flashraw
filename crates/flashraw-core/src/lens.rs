//! Lens calibration data that cameras embed in their raw files, kept as stored.
//!
//! The format readers fill [`EmbeddedLensData`] (in
//! [`RawMetadata::lens_calibration`](crate::RawMetadata::lens_calibration)); the
//! interpretation lives in the `flashraw` crate (`flashraw::lens`). The values are not
//! scaled, reordered or checked here, so that they can be inspected and reinterpreted.
//! DNG files carry their lens corrections as opcodes (in `FrameInfo::opcodes`) instead.

/// Embedded lens calibration of one maker's raw format.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum EmbeddedLensData {
    /// Sony ARW.
    Sony(SonyLensData),
    /// Panasonic RW2 and Leica RWL.
    Panasonic(PanasonicLensData),
    /// Olympus and OM System ORF.
    Olympus(OlympusLensData),
    /// Fujifilm RAF.
    Fujifilm(FujiLensData),
    /// Nikon Z NEF.
    Nikon(NikonLensData),
    /// Canon CR3 (newer bodies).
    Canon(CanonLensData),
}

/// Canon: the correction record of the CR3 timed metadata, and what is needed to read it.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct CanonLensData {
    /// The whole `CTMD` record of type 14, header included.
    pub correction_record: Vec<u8>,
    /// EXIF `FocalPlaneXResolution`: pixels per [`Self::focal_plane_resolution_unit`].
    pub focal_plane_x_resolution: Option<f64>,
    /// EXIF `FocalPlaneResolutionUnit` (2 inch, 3 centimetre).
    pub focal_plane_resolution_unit: Option<u16>,
    /// Value 7 of maker note tag 0x4016: the camera's distortion correction setting.
    pub distortion_setting: Option<u32>,
}

/// Sony: the correction tables of the raw image directory. Each starts with its own count.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct SonyLensData {
    /// Tag 0x7037, `DistortionCorrParams`.
    pub distortion: Vec<i16>,
    /// Tag 0x7035, `ChromaticAberrationCorrParams`.
    pub chromatic_aberration: Vec<i16>,
    /// Tag 0x7032, `VignettingCorrParams`.
    pub vignetting: Vec<i16>,
    /// Tag 0x7036: the camera's distortion correction setting.
    pub distortion_setting: Option<u16>,
    /// Tag 0x7034: the camera's chromatic aberration correction setting.
    pub chromatic_aberration_setting: Option<u16>,
    /// Tag 0x7031: the camera's shading correction setting.
    pub vignetting_setting: Option<u16>,
    /// Tables taken from the encrypted SR2 directory (0x7982, 0x7980, 0x797D) because the
    /// raw directory has none: older bodies.
    pub from_sr2: bool,
    /// Maker note tags 0x2013, 0x2012 and 0x2011: the camera's distortion, aberration and
    /// shading settings (0 off, 2 automatic, `0xFFFF_FFFF` not applicable).
    pub maker_note_settings: [Option<u32>; 3],
}

/// Panasonic and Leica: two blocks of the first directory.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct PanasonicLensData {
    /// Tag 0x0119, `DistortionInfo`, as little-endian words.
    pub distortion_info: Vec<i16>,
    /// Tag 0x011b, which holds the chromatic aberration table, as little-endian words.
    pub aberration_info: Vec<i16>,
}

/// Olympus and OM System: the maker note's `ImageProcessing` directory.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct OlympusLensData {
    /// Tag 0x150a, `DistortionCorrection2`.
    pub distortion: Vec<f32>,
    /// Tag 0x150c, `ChromaticAberrationCorrection`.
    pub chromatic_aberration: Vec<f32>,
    /// Tags 0x0614 and 0x0615: the size of the camera's full image.
    pub image_size: Option<(u32, u32)>,
}

/// Fujifilm: the rational tables of the raw image directory, as `(numerator, denominator)`.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct FujiLensData {
    /// Tag 0xF00B, `GeometricDistortionParams`.
    pub distortion: Vec<(i32, i32)>,
    /// Tag 0xF00F, `ChromaticAberrationParams`.
    pub chromatic_aberration: Vec<(i32, i32)>,
    /// Tag 0xF010, `VignettingParams`.
    pub vignetting: Vec<(i32, i32)>,
    /// Maker note tag 0x104d, `CropMode`.
    pub crop_mode: Option<u16>,
}

/// Nikon: entries of the TIFF structure inside the `NikonNEFInfo` tag (0xC7D5).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct NikonLensData {
    /// Whether the embedded structure is big-endian.
    pub big_endian: bool,
    /// Entry 0x0005, `DistortionInfo`.
    pub distortion: Vec<u8>,
    /// Entry 0x0006, `VignettingInfo`.
    pub vignetting: Vec<u8>,
    /// Entry 0x0007, the lateral chromatic aberration block.
    pub chromatic_aberration: Vec<u8>,
    /// Entry 0x0008, the displacement of the optical centre.
    pub center: Vec<u8>,
    /// Entry 0x000e, not interpreted.
    pub other: Vec<u8>,
}
