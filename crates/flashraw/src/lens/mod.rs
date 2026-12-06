//! Lens correction from the calibration cameras embed in their files: geometric distortion,
//! lateral chromatic aberration and vignetting. No lens database is involved.
//!
//! Nothing is corrected unless asked, except the warps a DNG file requires of a developed
//! image: set [`DecodeOptions::lens_correction`](crate::DecodeOptions::lens_correction)
//! for the RGB outputs, or take the models from [`FlashRaw::lens_corrections`] and apply them
//! yourself ([`LensModel`], [`correct_image`]).
//!
//! DNG files are corrected from their opcode lists (WarpRectilinear, WarpFisheye,
//! WarpRectilinear2, FixVignetteRadial). Sony ARW, Panasonic RW2 / Leica RWL, Olympus /
//! OM System ORF, Fujifilm RAF and Nikon Z NEF files are corrected from the maker's own
//! records. What is confirmed for each maker, and how, is in
//! [the design note](https://github.com/ybouane/flashraw/blob/main/docs/design/lens-correction.md).
//!
//! ```no_run
//! use flashraw::lens::LensCorrectionOptions;
//! use flashraw::{DecodeOptions, FlashRaw, OutputFormat};
//! # fn main() -> flashraw::Result<()> {
//! let raw = FlashRaw::open_path("photo.rw2")?;
//! let frame = raw.decode(DecodeOptions {
//!     lens_correction: Some(LensCorrectionOptions::default()),
//!     ..DecodeOptions::new(OutputFormat::Rgba8)
//! })?;
//! let report = frame.lens_correction.expect("requested");
//! println!("distortion corrected: {}", report.distortion);
//! # Ok(()) }
//! ```

mod dng;
pub(crate) mod engine;
mod kernel;
mod makers;
mod model;
pub(crate) mod pipeline;
mod stream;
#[cfg(feature = "gpu")]
pub(crate) use engine::GainTable;
#[cfg(feature = "gpu")]
pub(crate) use pipeline::{OnGpu, on_gpu};
#[cfg(feature = "gpu")]
pub(crate) fn is_one_pass(plan: &Plan) -> bool {
    // The GPU kernel has no opcodes after the warp.
    engine::one_pass(plan).is_some_and(|p| p.after.is_empty() && p.pre.is_empty())
}

pub use engine::{CorrectedImage, SamplingGrid, correct_image};
pub use model::{ChannelWarp, ChromaFn, GainFn, RadialFn, RadialGain, Warp};

use crate::{DecodeOptions, Demosaic, FlashRaw};
use flashraw_core::EmbeddedLensData;
use makers::{Geometry, Part};

/// Whether the camera's own correction settings count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum LensPolicy {
    /// Correct nothing; the decode is as without lens options.
    Off,
    /// Correct what the camera corrected in its own picture: a part the file records as
    /// switched off in the camera is left alone. Parts whose setting the file does not
    /// record are corrected.
    Camera,
    /// Correct everything asked for that the file has calibration for, whatever the camera
    /// was set to. The default: lens options are themselves a request.
    #[default]
    On,
}

impl LensPolicy {
    /// `"off"`, `"camera"` or `"on"`.
    pub fn name(self) -> &'static str {
        match self {
            LensPolicy::Off => "off",
            LensPolicy::Camera => "camera",
            LensPolicy::On => "on",
        }
    }
    /// The policy named as by [`LensPolicy::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        [LensPolicy::Off, LensPolicy::Camera, LensPolicy::On].into_iter().find(|v| v.name() == name)
    }
}

/// What to correct and how. The default corrects everything the file supports at full
/// strength, keeps the image size and resamples bicubically.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensCorrectionOptions {
    /// Whether the camera's own settings count.
    pub policy: LensPolicy,
    /// Geometric distortion.
    pub distortion: bool,
    /// Lateral (transverse) chromatic aberration.
    pub chromatic_aberration: bool,
    /// Vignetting (shading) towards the corners.
    pub vignetting: bool,
    /// How much of the geometric correction to apply, 0 to 1 (up to 2 over-corrects).
    pub distortion_strength: f32,
    /// How much of the aberration correction to apply, 0 to 2.
    pub chromatic_aberration_strength: f32,
    /// How much of the vignetting gain to apply, 0 to 2.
    pub vignetting_strength: f32,
    /// The area of the corrected image that is returned.
    pub crop: LensCrop,
    /// The resampling filter.
    pub resampling: Resampling,
    /// Also apply interpretations that samples do not confirm
    /// ([`CorrectionStatus::UnvalidatedModel`]).
    pub allow_experimental: bool,
}

impl Default for LensCorrectionOptions {
    fn default() -> Self {
        LensCorrectionOptions {
            policy: LensPolicy::On,
            distortion: true,
            chromatic_aberration: true,
            vignetting: true,
            distortion_strength: 1.0,
            chromatic_aberration_strength: 1.0,
            vignetting_strength: 1.0,
            crop: LensCrop::PreserveCanvas,
            resampling: Resampling::Bicubic,
            allow_experimental: false,
        }
    }
}

impl LensCorrectionOptions {
    pub(crate) fn validate(&self) -> crate::Result<()> {
        for (name, v) in [
            ("distortion_strength", self.distortion_strength),
            ("chromatic_aberration_strength", self.chromatic_aberration_strength),
            ("vignetting_strength", self.vignetting_strength),
        ] {
            if !(0.0..=2.0).contains(&v) {
                return Err(crate::Error::InvalidArgument(format!("{name} must be from 0 to 2, not {v}")));
            }
        }
        Ok(())
    }
}

/// The area returned after a geometric correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum LensCrop {
    /// The same size as without correction. Pixels the lens did not record repeat the
    /// nearest edge and are counted in [`LensReport::invalid_pixels`].
    #[default]
    PreserveCanvas,
    /// The largest centred rectangle of the same shape that the recorded image fills
    /// completely.
    AutoCrop,
    /// A canvas holding the whole corrected field of view; the pixels outside it are black.
    ExpandCanvas,
}

impl LensCrop {
    /// `"preserve"`, `"auto"` or `"expand"`.
    pub fn name(self) -> &'static str {
        match self {
            LensCrop::PreserveCanvas => "preserve",
            LensCrop::AutoCrop => "auto",
            LensCrop::ExpandCanvas => "expand",
        }
    }
    /// The policy named as by [`LensCrop::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        [LensCrop::PreserveCanvas, LensCrop::AutoCrop, LensCrop::ExpandCanvas].into_iter().find(|v| v.name() == name)
    }
}

/// The resampling filter of a geometric correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum Resampling {
    /// Two by two samples; fast, slightly soft.
    Bilinear,
    /// Catmull-Rom cubic, four by four samples.
    #[default]
    Bicubic,
    /// Lanczos with three lobes, six by six samples; sharpest and slowest.
    Lanczos3,
}

impl Resampling {
    /// `"bilinear"`, `"bicubic"` or `"lanczos3"`.
    pub fn name(self) -> &'static str {
        match self {
            Resampling::Bilinear => "bilinear",
            Resampling::Bicubic => "bicubic",
            Resampling::Lanczos3 => "lanczos3",
        }
    }
    /// The filter named as by [`Resampling::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3].into_iter().find(|v| v.name() == name)
    }
}

/// Whether one correction can be had from a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum CorrectionStatus {
    /// Recorded, interpreted and confirmed on samples.
    Available,
    /// The data is already part of the decoded image (a preview, for example).
    AlreadyApplied,
    /// Recorded in a form FlashRaw does not read.
    UnsupportedLayout,
    /// Recorded and readable, but the interpretation is not confirmed: applied only with
    /// [`LensCorrectionOptions::allow_experimental`].
    UnvalidatedModel,
    /// Recorded but damaged or implausible.
    InvalidMetadata,
    /// The file records none (or records that none is to be applied).
    #[default]
    NotPresent,
}

impl CorrectionStatus {
    /// `"available"`, `"already-applied"`, `"unsupported-layout"`, `"unvalidated-model"`,
    /// `"invalid-metadata"` or `"not-present"`.
    pub fn name(self) -> &'static str {
        match self {
            CorrectionStatus::Available => "available",
            CorrectionStatus::AlreadyApplied => "already-applied",
            CorrectionStatus::UnsupportedLayout => "unsupported-layout",
            CorrectionStatus::UnvalidatedModel => "unvalidated-model",
            CorrectionStatus::InvalidMetadata => "invalid-metadata",
            CorrectionStatus::NotPresent => "not-present",
        }
    }
}

/// One correction of a file.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct CorrectionInfo {
    /// Whether it can be had.
    pub status: CorrectionStatus,
    /// Whether the camera corrected this in its own picture, where the file says. It does
    /// not change `status`: calibration may be recorded with the camera's correction off.
    pub camera_setting: Option<bool>,
    /// Why, when it is not simply available.
    pub note: Option<String>,
}

/// Where the calibration of a file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LensSource {
    /// DNG opcode list 3.
    DngOpcodes,
    /// Sony's raw directory tables.
    Sony,
    /// Panasonic's blocks (also Leica RWL).
    Panasonic,
    /// The Olympus / OM System maker note.
    Olympus,
    /// Fujifilm's raw directory tables.
    Fujifilm,
    /// Nikon's `NikonNEFInfo`.
    Nikon,
    /// The correction record of a Canon CR3.
    Canon,
}

impl LensSource {
    /// `"dng"`, `"sony"`, `"panasonic"`, `"olympus"`, `"fujifilm"`, `"nikon"` or `"canon"`.
    pub fn name(self) -> &'static str {
        match self {
            LensSource::DngOpcodes => "dng",
            LensSource::Sony => "sony",
            LensSource::Panasonic => "panasonic",
            LensSource::Olympus => "olympus",
            LensSource::Fujifilm => "fujifilm",
            LensSource::Nikon => "nikon",
            LensSource::Canon => "canon",
        }
    }
}

/// One operation of a correction, in the order they apply to the captured image.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
// A plan has a handful of steps; boxing would only burden callers.
#[allow(clippy::large_enum_variant)]
pub enum LensStep {
    /// A geometric correction.
    Warp(Warp),
    /// A vignetting gain.
    Gain(RadialGain),
}

/// The correction of a file as mathematical operations (see [`Warp`] for the coordinates).
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct LensModel {
    /// The operations in order.
    pub steps: Vec<LensStep>,
}

/// What a file records about its lens, interpreted.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct LensCorrections {
    /// Where the calibration comes from; `None` when the file has none.
    pub source: Option<LensSource>,
    /// Geometric distortion.
    pub distortion: CorrectionInfo,
    /// Lateral chromatic aberration.
    pub chromatic_aberration: CorrectionInfo,
    /// Vignetting.
    pub vignetting: CorrectionInfo,
    /// The operations the given options apply.
    pub model: LensModel,
}

/// What a decode corrected ([`RawFrame::lens_correction`](crate::RawFrame::lens_correction)).
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct LensReport {
    /// Where the calibration came from; `None` when the file has none.
    pub source: Option<LensSource>,
    /// Geometric distortion was corrected.
    pub distortion: bool,
    /// Lateral chromatic aberration was corrected.
    pub chromatic_aberration: bool,
    /// Vignetting was corrected.
    pub vignetting: bool,
    /// `[x, y, width, height]` of the returned image (before orientation) in the corrected
    /// full-resolution coordinates of the active area. `x` and `y` are negative when an
    /// expanded canvas reaches past it.
    pub area: [i64; 4],
    /// Pixels of the returned image that the sensor did not record.
    pub invalid_pixels: u64,
    /// What was asked for and not done, and why.
    pub notes: Vec<String>,
}

/// A warp with the strengths it is applied at.
#[derive(Debug, Clone)]
pub(crate) struct WarpStep {
    pub warp: Warp,
    pub distortion: f64,
    pub aberration: f64,
}

/// A step of the plan: what the engine executes.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum PlanStep {
    Warp(WarpStep),
    /// `(gain, clamp, strength)`: DNG clips to white after each opcode, the makers' gains do
    /// not.
    Gain(RadialGain, bool, f64),
    /// DNG pixel opcodes of list 3 that keep their place between the lens operations.
    Opcodes(Vec<flashraw_codecs::dng_opcodes::Opcode>),
}

/// A file's correction for one set of options.
#[derive(Debug, Clone, Default)]
pub(crate) struct Plan {
    pub found: LensCorrections,
    pub steps: Vec<PlanStep>,
    /// Reconstructed highlights lie above white, so DNG gains must not clip.
    pub keeps_above_white: bool,
    /// Entries of DNG opcode list 3 the plan runs, by position.
    pub used: Vec<usize>,
    /// The largest strength applied (0 where a part is switched off or unavailable).
    pub distortion: f64,
    pub aberration: f64,
    pub vignetting: f64,
    pub options: LensCorrectionOptions,
}

impl Plan {
    /// Whether the plan changes any pixel.
    pub fn is_active(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, PlanStep::Warp(_) | PlanStep::Gain(..)))
    }

    /// The report of a decode that has not yet filled in the area.
    pub fn report(&self) -> LensReport {
        let mut notes = Vec::new();
        for (name, wanted, info) in [
            ("distortion", self.options.distortion, &self.found.distortion),
            ("chromatic aberration", self.options.chromatic_aberration, &self.found.chromatic_aberration),
            ("vignetting", self.options.vignetting, &self.found.vignetting),
        ] {
            let usable = info.status == CorrectionStatus::Available
                || (info.status == CorrectionStatus::UnvalidatedModel && self.options.allow_experimental);
            if wanted && usable && self.options.policy == LensPolicy::Camera && info.camera_setting == Some(false) {
                notes.push(format!("{name} not corrected: the camera had this correction off"));
            } else if wanted && !usable {
                let why = info.note.as_deref().map(|n| format!(": {n}")).unwrap_or_default();
                notes.push(format!("{name} not corrected ({}){why}", info.status.name()));
            }
        }
        LensReport {
            source: self.found.source,
            distortion: self.distortion > 0.0,
            chromatic_aberration: self.aberration > 0.0,
            vignetting: self.vignetting > 0.0,
            notes,
            ..LensReport::default()
        }
    }
}

fn info(status: CorrectionStatus, note: &str) -> CorrectionInfo {
    CorrectionInfo { status, camera_setting: None, note: (!note.is_empty()).then(|| note.to_string()) }
}

fn describe<T>(part: &Part<T>) -> CorrectionInfo {
    match part {
        Part::Ready(_) => info(CorrectionStatus::Available, ""),
        Part::Experimental(_, why) => info(CorrectionStatus::UnvalidatedModel, why),
        Part::Missing(status, why) => info(*status, why),
    }
}

fn usable<T>(part: Part<T>, experimental: bool) -> Option<T> {
    match part {
        Part::Ready(v) => Some(v),
        Part::Experimental(v, _) if experimental => Some(v),
        _ => None,
    }
}

/// The corrections of `raw` for `options`, as a standard decode applies them: what a DNG
/// requires is included whatever the options say.
pub(crate) fn plan(raw: &FlashRaw<'_>, options: &LensCorrectionOptions) -> Plan {
    let mode = dng::Mode { required: true, only_required: false, half_size: false, resident: false, pixel_ops: true };
    plan_for(raw, options, mode)
}

/// The lens plan of a decode: what the lens options ask for and what the file requires of a
/// developed image. `None` when neither applies.
pub(crate) fn decode_plan(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Option<Plan> {
    let resident = opts.output.is_gpu_resident();
    let half_size = opts.demosaic == Demosaic::HalfSize;
    let developed = opts.output.host_equivalent().is_rgb();
    let mode = dng::Mode {
        required: opts.apply_opcodes && developed,
        only_required: opts.lens_correction.is_none(),
        half_size,
        resident,
        pixel_ops: opts.apply_opcodes && !resident,
    };
    match &opts.lens_correction {
        Some(options) => Some(plan_for(raw, options, mode)),
        None if mode.required => {
            let mut plan = dng::plan(raw, (0.0, 0.0, 0.0), mode)?;
            // The canvas of the specification: the default crop is chosen to fit it.
            plan.options = LensCorrectionOptions {
                distortion: false,
                chromatic_aberration: false,
                vignetting: false,
                crop: LensCrop::PreserveCanvas,
                ..LensCorrectionOptions::default()
            };
            Some(plan)
        }
        None => None,
    }
}

fn plan_for(raw: &FlashRaw<'_>, options: &LensCorrectionOptions, mode: dng::Mode) -> Plan {
    let info = raw.frame_info();
    let strength = |on: bool, s: f32| if on { f64::from(s) } else { 0.0 };
    let on = options.policy != LensPolicy::Off;
    let wanted = (
        strength(on && options.distortion, options.distortion_strength),
        strength(on && options.chromatic_aberration, options.chromatic_aberration_strength),
        strength(on && options.vignetting, options.vignetting_strength),
    );
    let mut plan = dng::plan(raw, wanted, mode).unwrap_or_else(|| match &raw.metadata().lens_calibration {
        Some(data) => maker_plan(data, info, wanted, options),
        None => Plan::default(),
    });
    plan.options = *options;
    plan.found.model = LensModel {
        steps: plan
            .steps
            .iter()
            .filter_map(|s| match s {
                PlanStep::Warp(w) => Some(LensStep::Warp(w.warp.clone())),
                PlanStep::Gain(g, ..) => Some(LensStep::Gain(g.clone())),
                PlanStep::Opcodes(_) => None,
            })
            .collect(),
    };
    plan
}

fn maker_plan(
    data: &EmbeddedLensData,
    info: &flashraw_core::FrameInfo,
    (distortion, aberration, vignetting): (f64, f64, f64),
    options: &LensCorrectionOptions,
) -> Plan {
    let (a, c) = (info.active_area, info.crop);
    let geometry = Geometry {
        center: [
            f64::from(c.x) - f64::from(a.x) + (f64::from(c.width) - 1.0) / 2.0,
            f64::from(c.y) - f64::from(a.y) + (f64::from(c.height) - 1.0) / 2.0,
        ],
        width: f64::from(c.width),
        height: f64::from(c.height),
    };
    let source = match data {
        EmbeddedLensData::Sony(_) => Some(LensSource::Sony),
        EmbeddedLensData::Panasonic(_) => Some(LensSource::Panasonic),
        EmbeddedLensData::Olympus(_) => Some(LensSource::Olympus),
        EmbeddedLensData::Fujifilm(_) => Some(LensSource::Fujifilm),
        EmbeddedLensData::Nikon(_) => Some(LensSource::Nikon),
        EmbeddedLensData::Canon(_) => Some(LensSource::Canon),
        _ => None,
    };
    let cal = makers::interpret(data, &geometry);
    let with_setting = |info: CorrectionInfo, camera_setting| CorrectionInfo { camera_setting, ..info };
    let [distortion_set, aberration_set, vignetting_set] = cal.camera;
    let found = LensCorrections {
        source,
        distortion: with_setting(describe(&cal.distortion), distortion_set),
        chromatic_aberration: with_setting(describe(&cal.aberration), aberration_set),
        vignetting: with_setting(describe(&cal.vignetting), vignetting_set),
        model: LensModel::default(),
    };
    let experimental = options.allow_experimental;
    // Under the camera policy a part the camera left alone stays alone.
    let follows = |setting: Option<bool>| options.policy != LensPolicy::Camera || setting != Some(false);
    let radial = usable(cal.distortion, experimental).filter(|_| distortion > 0.0 && follows(distortion_set));
    let chroma = usable(cal.aberration, experimental).filter(|_| aberration > 0.0 && follows(aberration_set));
    let gain = usable(cal.vignetting, experimental)
        .filter(|_| vignetting > 0.0 && follows(vignetting_set))
        .map(|gain| RadialGain { center: cal.center, radius: cal.radius, pixel_aspect: 1.0, gain })
        .filter(|g| g.is_plausible(makers::MAX_RADIUS));
    let mut plan = Plan {
        found,
        distortion: if radial.is_some() { distortion } else { 0.0 },
        aberration: if chroma.is_some() { aberration } else { 0.0 },
        vignetting: if gain.is_some() { vignetting } else { 0.0 },
        ..Plan::default()
    };
    // Vignetting describes the image as captured, so it applies before the geometry.
    if let Some(g) = gain {
        plan.steps.push(PlanStep::Gain(g, false, vignetting));
    }
    if radial.is_some() || chroma.is_some() {
        let green = radial.unwrap_or(RadialFn::Identity);
        let mut channels: [ChannelWarp; 3] = std::array::from_fn(|_| ChannelWarp::radial(green.clone()));
        if let Some([red, blue]) = chroma {
            channels[0].chroma = Some(red);
            channels[2].chroma = Some(blue);
        }
        let warp = Warp { center: cal.center, radius: cal.radius, pixel_aspect: 1.0, channels };
        let (distortion, aberration) = (plan.distortion, plan.aberration);
        plan.steps.push(PlanStep::Warp(WarpStep { warp, distortion, aberration }));
    }
    plan
}

impl FlashRaw<'_> {
    /// What the file records about its lens, and the operations a decode with `options`
    /// would apply (no pixels are decoded). A warp a DNG requires is among them whatever the
    /// options say.
    pub fn lens_corrections(&self, options: &LensCorrectionOptions) -> LensCorrections {
        plan(self, options).found
    }
}
