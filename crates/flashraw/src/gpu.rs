//! GPU backend integration (feature `gpu`): backend selection for [`Backend::Auto`],
//! the GPU decode path for [`Backend::Gpu`], GPU-resident outputs
//! (`OutputFormat::Gpu*` → [`RawPixelData::Gpu`]) and downloads.
//!
//! Data path: if the format exposes a bit-packed payload
//! ([`crate::Capabilities::gpu_unpack`]) the *file bytes* are uploaded and unpacked on
//! the GPU inside the fused kernel; otherwise the CPU decodes (entropy decoding is
//! sequential) and the u16/f32 samples are uploaded once. Post-processing runs on the
//! GPU and the result is downloaded or left on the device. See `docs/gpu.md`.

use crate::highlights::ClipField;
use crate::options::{Backend, DecodeOptions, OutputFormat};
use crate::{FlashRaw, RawFrame, RawPixelData, process};
use flashraw_core::{
    Error, FrameInfo, Orientation, PackedPayload, PixelData, Profiler, RawImage, Rect, Result, SampleFormat,
    SensorLayout, Stage,
};
use flashraw_gpu::policy::{self, CpuCosts, Decision, WorkOutput, Workload};
use flashraw_gpu::{DevelopOutput, DevelopSpec, GpuFrame, GpuOp, HostPixels};
use std::sync::{Arc, Mutex, OnceLock};

pub use flashraw_gpu::policy::GpuCalibration;
pub use flashraw_gpu::{
    AdapterClass, GpuAdapterInfo, GpuContext, GpuImage, GpuPixelFormat, GpuTile, NoiseModel, NoiseModels, adapter_info,
    init, set_context, try_context, wgpu,
};

/// [`crate::lens::correct_image`] on the GPU: apply the lens corrections of `raw` to an image
/// you developed yourself and hold on the GPU, three linear f32 channels covering the whole
/// active area (at full or half resolution), in sensor orientation. Aberration is only right
/// when the channels are still the camera's (before the colour matrix). The result covers the
/// default crop, as [`crate::lens::LensCorrectionOptions::crop`] adjusts it, and stays on the
/// device. Plans of several passes (DNG pixel opcodes among the lens operations) fail with
/// [`Error::NotAvailable`]; use the CPU function for them.
pub async fn lens_correct_linear(
    raw: &FlashRaw<'_>,
    input: &GpuImage,
    options: &crate::lens::LensCorrectionOptions,
) -> Result<(GpuImage, crate::lens::LensReport)> {
    options.validate()?;
    let info = raw.frame_info();
    let active = info.active_area;
    let (width, height) = (input.width(), input.height());
    let step = if (width, height) == (active.width, active.height) {
        1.0
    } else if (width, height) == (active.width / 2, active.height / 2) {
        2.0
    } else {
        return Err(Error::InvalidArgument(format!(
            "the image must cover the active area ({}x{}, or half of it), not {width}x{height}",
            active.width, active.height
        )));
    };
    let plan = crate::lens::plan(raw, options);
    let window = Rect::full(active.width, active.height);
    let crop = Rect::new(
        info.crop.x.saturating_sub(active.x),
        info.crop.y.saturating_sub(active.y),
        info.crop.width,
        info.crop.height,
    );
    let c = crate::lens::on_gpu(&plan, info, (window, 0, 0), crop, step)
        .ok_or_else(|| Error::NotAvailable("this lens correction takes several passes: use the CPU".into()))?;
    let (source, destination) = (lens_gains(&c.source_gains), lens_gains(&c.destination_gains));
    let ctx = input.context().clone();
    let (run, outside) = ctx.lens(input, &lens_spec(&c, &source, &destination, None)).await?;
    let mut report = c.report;
    report.invalid_pixels = outside;
    Ok((run.image, report))
}

/// The kernel's description of a correction.
fn lens_spec<'a>(
    c: &'a crate::lens::OnGpu,
    source_gains: &'a [flashraw_gpu::LensGain<'a>],
    destination_gains: &'a [flashraw_gpu::LensGain<'a>],
    finish: Option<DevelopSpec<'a>>,
) -> flashraw_gpu::LensSpec<'a> {
    flashraw_gpu::LensSpec {
        width: c.area.width as u32,
        height: c.area.height as u32,
        cell: c.grid.cell,
        columns: c.grid.columns,
        rows: c.grid.rows,
        positions: [&c.grid.positions[0], &c.grid.positions[1], &c.grid.positions[2]],
        origin: [c.area.x as f32, c.area.y as f32],
        step: c.area.step as f32,
        source_gains,
        destination_gains,
        filter: match c.resampling {
            crate::lens::Resampling::Bilinear => 0,
            crate::lens::Resampling::Bicubic => 1,
            crate::lens::Resampling::Lanczos3 => 2,
        },
        black_outside: c.black_outside,
        finish,
    }
}

/// The global GPU context (initialised on first use on native; see [`init`] for the browser).
pub fn context() -> Result<Arc<GpuContext>> {
    flashraw_gpu::context()
}

/// The noise reduction of [`DecodeOptions::luma_noise_reduction`] and
/// [`DecodeOptions::chroma_noise_reduction`] (strengths 0 to 1) on a linear RGB image already on
/// the GPU, for applications that develop on the GPU themselves: wrap the image with
/// [`GpuImage::from_buffer`] (or [`GpuImage::from_tiles`]) on the device of a
/// [`GpuContext::from_device`] context. The result is linear f32 RGB, the same size.
///
/// The input is 3-channel f32, row-major and unpadded, in the state FlashRaw denoises its own
/// develop: linear light, after white balance, the colour matrix and exposure, before any tone
/// curve, sharpening or local adjustment. The luma and colour planes are split with Rec. 709
/// weights, which suits linear sRGB primaries (what the strengths were calibrated with; values
/// outside 0 to 1 are fine). The noise is measured on the image, so no scale is assumed.
///
/// Pass the returned [`NoiseModels`] back as `noise` to denoise the same image again at other
/// strengths without measuring it again (see [`GpuContext::denoise_cached`] for when they are
/// reused); measure with both strengths above 0 to get models that serve every strength.
pub async fn denoise_linear(
    input: &GpuImage,
    luma: f32,
    chroma: f32,
    noise: Option<Arc<NoiseModels>>,
) -> Result<(GpuImage, Arc<NoiseModels>)> {
    let spec = crate::denoise::gpu_spec(input.width(), input.height(), luma, chroma, DevelopOutput::LinearRgbF32);
    let ctx = input.context().clone();
    let (run, models) = ctx.denoise_cached(input, &spec, noise).await?;
    Ok((run.image, models))
}

/// Blocking [`denoise_linear`] (native only).
#[cfg(not(target_arch = "wasm32"))]
pub fn denoise_linear_blocking(
    input: &GpuImage,
    luma: f32,
    chroma: f32,
    noise: Option<Arc<NoiseModels>>,
) -> Result<(GpuImage, Arc<NoiseModels>)> {
    flashraw_gpu::block_on(denoise_linear(input, luma, chroma, noise))
}

/// Run the one-time GPU and CPU calibrations used by [`Backend::Auto`] now (e.g. at
/// application start-up) instead of on the first large decode.
#[cfg(not(target_arch = "wasm32"))]
pub fn calibrate() -> Result<(GpuCalibration, CpuCosts)> {
    let ctx = flashraw_gpu::context()?;
    Ok((ctx.calibration_blocking(), cpu_costs()))
}

/// What [`Backend::Auto`] would choose for this file and options (`None` when the
/// decision does not involve the GPU at all, e.g. raw outputs or tiny frames).
pub fn auto_decision(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Option<Decision> {
    let opts = &opts.clone().resolved().ok()?;
    let mut w = workload(raw, opts)?;
    let ctx = flashraw_gpu::context().ok()?;
    // Frames beyond one storage binding run tiled; the cost model charges the bands.
    w.bands = ctx.estimate_bands(w.upload_bytes, w.output_bytes());
    #[cfg(not(target_arch = "wasm32"))]
    let g = ctx.calibration_blocking();
    #[cfg(target_arch = "wasm32")]
    let g = ctx.cached_calibration().unwrap_or_else(|| GpuCalibration::defaults(ctx.info().class));
    w.observed_gpu_px_per_ms = ctx.observed_px_per_ms(w.algorithm());
    Some(policy::decide(ctx.info().class, &g, &cpu_costs(), &w))
}

/// Packed payload usable by the GPU path (same geometry as the frame, integer CFA/mono
/// samples, no black level measured from masked pixels).
fn gpu_packed<'a>(raw: &'a FlashRaw<'_>) -> Option<PackedPayload<'a>> {
    let info = raw.decoder.frame_info();
    raw.decoder.packed_payload().filter(|p| {
        !info.black_from_masked
            && info.cpp == 1
            && info.sample_format == SampleFormat::U16
            && p.width == info.width
            && p.height == info.height
            && p.is_complete()
    })
}

fn workload(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Option<Workload> {
    let info = raw.decoder.frame_info();
    let full = Rect::full(info.width, info.height);
    let win = opts.region.and_then(|r| r.intersect(&full)).unwrap_or(full);
    let samples = win.width as u64 * win.height as u64 * info.cpp as u64;
    // Highlight reconstruction builds its field from the sensor data on the CPU, which then
    // also unpacks it.
    let packed = gpu_packed(raw).filter(|_| !rebuilds(opts));
    let half_size = opts.demosaic == crate::Demosaic::HalfSize;
    let output = match opts.output.host_equivalent() {
        OutputFormat::RawU16 => WorkOutput::RawU16,
        OutputFormat::NormalizedF32 => WorkOutput::Normalized,
        OutputFormat::LinearRgbF32 => WorkOutput::Rgb { bytes_per_px: 12, half_size },
        OutputFormat::Rgba8 => WorkOutput::Rgb { bytes_per_px: 4, half_size },
        // Computed as 4-sample 16-bit pixels, downloaded as 3.
        OutputFormat::Rgb16 | OutputFormat::LinearRgb16 | OutputFormat::LinearRgbF16 => {
            WorkOutput::Rgb { bytes_per_px: 8, half_size }
        }
        _ => return None,
    };
    let bytes_per_sample = if info.sample_format == SampleFormat::F32 { 4 } else { 2 };
    Some(Workload {
        samples,
        upload_bytes: match packed {
            Some(p) => (p.data.len() as u64).min(p.row_stride as u64 * win.bottom() as u64),
            None => samples * bytes_per_sample,
        },
        packed: packed.is_some(),
        output,
        resident: opts.output.is_gpu_resident(),
        bands: 1,
        edge_aware: opts.demosaic == crate::Demosaic::EdgeAware
            || (opts.demosaic == crate::Demosaic::Ahd && !info.cfa.is_some_and(|c| c.is_bayer())),
        ahd: opts.demosaic == crate::Demosaic::Ahd && info.cfa.is_some_and(|c| c.is_bayer()),
        denoise_luma: opts.luma_noise_reduction > 0.0,
        denoise_chroma: opts.chroma_noise_reduction > 0.0,
        lens: active_lens(raw, opts).is_some(),
        observed_gpu_px_per_ms: None,
    })
}

/// Highlight reconstruction applies to this decode.
fn rebuilds(opts: &DecodeOptions) -> bool {
    opts.highlights == crate::Highlights::Reconstruct && opts.output.host_equivalent().is_rgb()
}

/// Highlight reconstruction the GPU does not do: data without a field (four colours,
/// camera-balanced, tiny regions), or together with a lens correction.
fn rebuild_needs_cpu(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> bool {
    if !rebuilds(opts) {
        return false;
    }
    let info = raw.frame_info();
    let full = Rect::full(info.width, info.height);
    let win = opts.region.and_then(|r| r.intersect(&full)).unwrap_or(full);
    !ClipField::covers(info, win.width, win.height) || active_lens(raw, opts).is_some()
}

/// Luma or chroma noise reduction is set (it applies to the RGB outputs).
fn denoises(opts: &DecodeOptions) -> bool {
    opts.luma_noise_reduction > 0.0 || opts.chroma_noise_reduction > 0.0
}

/// The edge-aware demosaic of a frame for the GPU kernels: the CPU plan (tables, CFA phase at
/// `origin`) with the smoothing weight from the noise of the frame, `None` for anything the CPU
/// edge-aware demosaic leaves to the bilinear one (several components per pixel, patterns that are
/// neither Bayer nor X-Trans). `fetch(y, row)` fills `row` (`width` samples) with the normalised
/// mosaic row `y`; `wb` is the balance of the mosaic (the green multiplier scales the noise).
pub fn edge_spec(
    info: &FrameInfo,
    origin: (u32, u32),
    (width, height): (usize, usize),
    wb: [f32; 4],
    fetch: &mut dyn FnMut(usize, &mut [f32]),
) -> Option<flashraw_gpu::EdgeSpec> {
    if info.cpp != 1 {
        return None;
    }
    let mut plan = process::edge_plan(info.cfa.as_ref()?, origin)?;
    plan.set_noise_from(width, height, wb[1], fetch);
    Some(plan.gpu_spec())
}

/// The AHD demosaic of a Bayer frame for the GPU kernels (CFA phase at `origin`), `None` for
/// frames the CPU AHD does not develop itself (several components per pixel, patterns that are
/// not Bayer).
pub fn ahd_spec(info: &FrameInfo, origin: (u32, u32)) -> Option<flashraw_gpu::EdgeSpec> {
    if info.cpp != 1 || !info.cfa.as_ref()?.is_bayer() {
        return None;
    }
    process::edge_plan(info.cfa.as_ref()?, origin)?.gpu_ahd_spec()
}

fn lens_gains(tables: &[crate::lens::GainTable]) -> Vec<flashraw_gpu::LensGain<'_>> {
    tables
        .iter()
        .map(|t| {
            let (center, aspect, scale, values, clip) = t.parts();
            flashraw_gpu::LensGain { center, aspect, scale, values, clip }
        })
        .collect()
}

/// The lens correction of a decode, when it changes pixels of this file.
fn active_lens(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Option<crate::lens::Plan> {
    let c = raw.corrections(opts).ok()?;
    c.plan.filter(|p| c.run && p.is_active())
}

/// A lens correction the GPU kernel does not do: several passes, a region (which is cut from the
/// corrected whole), noise reduction after it, or a gain table map.
fn lens_needs_cpu(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> bool {
    let Some(plan) = active_lens(raw, opts) else { return false };
    let info = raw.frame_info();
    let gain = opts
        .output
        .host_equivalent()
        .rgb_encoding()
        .is_some_and(|enc| raw.gain_placement(opts, enc, (0, 0), info.crop, info.active_area).is_some());
    opts.region.is_some() || denoises(opts) || gain || !crate::lens::is_one_pass(&plan)
}

/// The settings that only the CPU pipeline develops (PPG and RCD demosaics, the `blend`
/// highlight mode, the white balance modes, the edge-aware demosaic's smoothing levels, the
/// chromatic aberration correction, camera profiles and some lens corrections), by name.
fn cpu_settings(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Vec<&'static str> {
    let mut named = Vec::new();
    let mut add = |on: bool, name: &'static str| {
        if on {
            named.push(name);
        }
    };
    add(opts.highlights == crate::Highlights::Blend, "the blend highlight mode");
    add(rebuild_needs_cpu(raw, opts), "highlight reconstruction with a lens correction or of data without a field");
    add(matches!(opts.demosaic, crate::Demosaic::Ppg | crate::Demosaic::Rcd), "the PPG or RCD demosaic");
    add(
        opts.white_balance != crate::WhiteBalanceMode::AsShot || opts.white_balance_multipliers.is_some(),
        "a white balance mode",
    );
    add(opts.noise_reduction != crate::NoiseReduction::Auto, "a demosaic smoothing level");
    add(opts.chromatic_aberration, "chromatic aberration correction");
    add(opts.camera_profile.is_some(), "a camera profile");
    add(
        lens_needs_cpu(raw, opts),
        "a lens correction of several passes, of a region or with noise reduction or a gain table map",
    );
    named
}

/// Whether the settings can only be developed on the CPU. A GPU-resident output cannot move
/// there, so that is an error. Every way into the GPU path asks this: the settings of a decode
/// are never dropped to keep it on the GPU.
fn needs_cpu(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Result<bool> {
    // Fails for a required opcode that neither path (or, for a resident result, the GPU) runs.
    let lists = raw.corrections(opts)?.lists;
    let resident = opts.output.is_gpu_resident();
    let base = opts.output.host_equivalent();
    if !cpu_settings(raw, opts).is_empty() && !matches!(base, OutputFormat::RawU16 | OutputFormat::NormalizedF32) {
        if resident {
            return Err(Error::NotAvailable(
                "GPU-resident RGB output with the PPG or RCD demosaic, the blend highlight mode, highlight reconstruction with a lens correction or of four-colour data, white balance modes, a noise level, chromatic aberration correction, a lens correction of several passes, of a region or with noise reduction, or a camera profile".into(),
            ));
        }
        return Ok(true);
    }
    // Output ICC profiles are applied by the CPU pipeline (the GPU kernels know the built-in
    // colour spaces only).
    if opts.output_profile.is_some() {
        if resident {
            return Err(Error::InvalidArgument(
                "GPU-resident outputs support the built-in colour spaces only, not output profiles".into(),
            ));
        }
        return Ok(true);
    }
    // DNG opcode lists that change this output are applied by the CPU pipeline.
    if !resident && lists.is_some_and(|l| l.any_pixel_ops()) && !matches!(opts.backend, Backend::Cpu | Backend::CpuSimd)
    {
        return Ok(true);
    }
    // Four-colour CFAs and staggered lattices are developed on the CPU only (the GPU kernels
    // have three channels and a square grid).
    let rgb = matches!(base, OutputFormat::LinearRgbF32 | OutputFormat::Rgba8);
    let cpu_only = raw.frame_info().cfa.and_then(|p| p.four_colour_order()).is_some()
        || crate::stagger::of(raw.metadata(), raw.frame_info()).is_some();
    if rgb && cpu_only {
        if resident {
            return Err(Error::NotAvailable("GPU-resident RGB output of a four-colour or staggered sensor".into()));
        }
        return Ok(true);
    }
    Ok(false)
}

/// Why a decode that asked for [`Backend::Gpu`] runs on the CPU: the settings only the CPU
/// develops, or an output whose CPU decode is the result.
fn cpu_reason(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> String {
    let mut named = cpu_settings(raw, opts);
    if opts.output_profile.is_some() {
        named.push("an output ICC profile");
    }
    let info = raw.frame_info();
    if info.cfa.and_then(|p| p.four_colour_order()).is_some() || crate::stagger::of(raw.metadata(), info).is_some() {
        named.push("a four-colour or staggered sensor");
    }
    if named.is_empty() && raw.corrections(opts).ok().and_then(|c| c.lists).is_some_and(|l| l.any_pixel_ops()) {
        named.push("DNG pixel opcodes");
    }
    match named.is_empty() {
        true => "the CPU decode is the result of this output".to_string(),
        false => format!("developed on the CPU, which alone does {}", named.join(", ")),
    }
}

/// Decide whether this decode runs on the GPU. `Ok(None)` = CPU path.
fn select(raw: &FlashRaw<'_>, opts: &DecodeOptions) -> Result<Option<(Arc<GpuContext>, Option<String>)>> {
    if needs_cpu(raw, opts)? {
        return Ok(None);
    }
    let resident = opts.output.is_gpu_resident();
    let base = opts.output.host_equivalent();
    match opts.backend {
        Backend::Cpu | Backend::CpuSimd => {
            if resident {
                return Err(Error::InvalidArgument(format!(
                    "{:?} is a GPU-resident output; use `Backend::Gpu` or `Backend::Auto`",
                    opts.output
                )));
            }
            Ok(None)
        }
        Backend::Gpu => {
            // Raw output of an entropy-coded file: the CPU decode *is* the result.
            if base == OutputFormat::RawF32 || (base == OutputFormat::RawU16 && !resident && gpu_packed(raw).is_none())
            {
                return Ok(None);
            }
            Ok(Some((forced_context(opts)?, None)))
        }
        Backend::Auto => {
            if resident {
                return Ok(Some((forced_context(opts)?, Some("GPU-resident output".into()))));
            }
            // Raw outputs never touch the GPU under Auto (transfer-bound, see docs/gpu.md):
            // this also keeps the default `decode()` free of any GPU initialisation.
            if matches!(base, OutputFormat::RawU16 | OutputFormat::RawF32) || cfg!(target_arch = "wasm32") {
                return Ok(None);
            }
            let Some(w) = workload(raw, opts) else { return Ok(None) };
            if w.samples < policy::MIN_GPU_SAMPLES {
                return Ok(None);
            }
            let Ok(ctx) = flashraw_gpu::context() else { return Ok(None) };
            if ctx.info().class == AdapterClass::Software {
                return Ok(None);
            }
            match auto_decision(raw, opts) {
                Some(d) if d.use_gpu => Ok(Some((ctx, Some(format!("auto: {}", d.reason))))),
                _ => Ok(None),
            }
        }
    }
}

/// The context for a decode that must run on the GPU, refusing software adapters unless the
/// options allow them.
fn forced_context(opts: &DecodeOptions) -> Result<Arc<GpuContext>> {
    let ctx = flashraw_gpu::context()?;
    refuse_software(&ctx, opts)?;
    Ok(ctx)
}

fn refuse_software(ctx: &GpuContext, opts: &DecodeOptions) -> Result<()> {
    if ctx.info().class == AdapterClass::Software && !opts.allow_software_gpu {
        return Err(Error::GpuUnavailable(format!(
            "the only adapter is a software rasteriser ({}), which is slower than the CPU backend; \
             set `allow_software_gpu` (JavaScript `allowSoftwareGpu`, CLI `--allow-software-gpu`) to run on it anyway",
            ctx.info()
        )));
    }
    Ok(())
}

/// A GPU failure that the same decode on the CPU does not share.
fn recoverable(e: &Error) -> bool {
    matches!(e, Error::GpuDeviceLost(_) | Error::GpuUnavailable(_) | Error::OutOfMemory(_) | Error::LimitExceeded(_))
}

/// May this decode move to the CPU after a GPU failure? Only when the library chose the GPU
/// itself and the result is host memory: a forced GPU reports the error, and a GPU-resident
/// result has no CPU equivalent.
fn may_fall_back(opts: &DecodeOptions, e: &Error) -> bool {
    opts.backend == Backend::Auto && !opts.output.is_gpu_resident() && recoverable(e)
}

/// What the GPU hook did.
pub(crate) enum Ran {
    // The browser cannot block on the GPU: there this path only ever stays on the CPU.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Gpu(Box<RawFrame>),
    /// Decode on the CPU; `fallback` says why when the GPU was tried first.
    Cpu { fallback: Option<String> },
}

/// Hook called by `FlashRaw::decode_inner`: runs the decode on the GPU when selected.
pub(crate) fn decode(raw: &FlashRaw<'_>, opts: &DecodeOptions, t0: f64, profiler: &Profiler) -> Result<Ran> {
    let Some((ctx, why)) = select(raw, opts)? else {
        // Asking for the GPU and getting the CPU is not silent: the frame says why.
        let fallback = (opts.backend == Backend::Gpu).then(|| cpu_reason(raw, opts));
        return Ok(Ran::Cpu { fallback });
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        // The GPU path blocks this thread, so the token can be the thread's: the kernels check
        // it between tiles.
        let _cancel = flashraw_core::cancel::enter(opts.cancel.clone());
        match flashraw_gpu::block_on(run(raw, opts, t0, profiler, ctx, why)) {
            Ok(frame) => Ok(Ran::Gpu(Box::new(frame))),
            Err(e) if may_fall_back(opts, &e) => {
                live(opts)?;
                Ok(Ran::Cpu { fallback: Some(e.to_string()) })
            }
            Err(e) => Err(e),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (ctx, why, t0, profiler);
        Err(Error::GpuUnavailable(
            "synchronous GPU decoding is unavailable in the browser; use `decode_gpu_async`".into(),
        ))
    }
}

impl FlashRaw<'_> {
    /// Asynchronous GPU decode (required in the browser, where the GPU cannot be
    /// waited on synchronously; also usable on native). Uses the GPU path (call
    /// `flashraw::gpu::init().await` first in the browser), except for settings that only the
    /// CPU pipeline develops (some highlight modes and demosaics, camera profiles, output
    /// profiles, lens correction, DNG opcode lists, ...): those run there, like in
    /// [`FlashRaw::decode`].
    pub async fn decode_gpu_async(&self, opts: DecodeOptions) -> Result<RawFrame> {
        let mut opts = opts.resolved()?;
        opts.demosaic = opts.demosaic.resolve_for(self.frame_info().cfa.as_ref(), opts.noise_reduction);
        if needs_cpu(self, &opts)? {
            let why = cpu_reason(self, &opts);
            let mut frame = self.decode(DecodeOptions { backend: Backend::Auto, allow_software_gpu: false, ..opts })?;
            frame.stats.backend.gpu_fallback.get_or_insert(why);
            return Ok(frame);
        }
        live(&opts)?;
        let t0 = flashraw_core::profile::now_ms();
        let profiler = Profiler::new();
        profiler.record(Stage::ContainerParse, self.parse_ms);
        let r = async {
            let ctx = match flashraw_gpu::try_context() {
                Some(c) => c,
                None => flashraw_gpu::init().await?,
            };
            refuse_software(&ctx, &opts)?;
            run(self, &opts, t0, &profiler, ctx, None).await
        }
        .await;
        live(&opts)?;
        match r {
            Err(e) if may_fall_back(&opts, &e) => {
                let mut frame =
                    self.decode(DecodeOptions { backend: Backend::Cpu, allow_software_gpu: false, ..opts })?;
                frame.stats.backend.gpu_fallback = Some(e.to_string());
                Ok(frame)
            }
            r => r,
        }
    }
}

/// `Err(Error::Cancelled)` once the decode's token is cancelled. The GPU work itself cannot be
/// recalled once submitted, so the GPU path stops between its stages.
fn live(opts: &DecodeOptions) -> Result<()> {
    match &opts.cancel {
        Some(t) if t.is_cancelled() => Err(Error::Cancelled),
        _ => Ok(()),
    }
}

fn host_data(px: HostPixels) -> RawPixelData {
    match px {
        HostPixels::U8(v) => RawPixelData::U8(v),
        HostPixels::U16(v) => RawPixelData::U16(v),
        HostPixels::F32(v) => RawPixelData::F32(v),
    }
}

async fn run(
    raw: &FlashRaw<'_>,
    opts: &DecodeOptions,
    t0: f64,
    profiler: &Profiler,
    ctx: Arc<GpuContext>,
    why: Option<String>,
) -> Result<RawFrame> {
    let info = raw.decoder.frame_info();
    let base = opts.output.host_equivalent();
    let resident = opts.output.is_gpu_resident();
    let lists = raw.corrections(opts)?.lists;
    let full = Rect::full(info.width, info.height);
    let win = match opts.region {
        Some(r) => r.intersect(&full).ok_or_else(|| Error::InvalidArgument(format!("region {r} outside {full}")))?,
        None => full,
    };
    let threads = flashraw_core::par::threads();
    let levels = process::Levels::new(opts.exposure, opts.black_point, opts.white_point)?;
    let output = match base.rgb_encoding() {
        Some(_) => Some(crate::icc::OutputSetup::resolve(opts)?),
        None => None,
    };
    let mut black = info.black_level.clone();
    let packed = gpu_packed(raw).filter(|_| !rebuilds(opts));
    let img: Option<RawImage>;
    let dctx = crate::decode_context(opts, profiler, threads > 1, cfg!(feature = "simd"));
    let (frame, decode_backend) = match &packed {
        Some(p) => {
            img = None;
            (GpuFrame::from_packed(p).with_window(win), format!("GPU unpack ({})", ctx.info().name))
        }
        None => {
            live(opts)?;
            let (decoded, measured) =
                flashraw_core::cancel::scope(opts.cancel.as_ref(), || raw.decode_window(&dctx, win, profiler))?;
            live(opts)?;
            if let Some(b) = measured {
                black = b;
            }
            img = Some(decoded);
            let d = img.as_ref().expect("just set");
            let f = match &d.data {
                PixelData::U16(v) => GpuFrame::from_u16(v, d.width, d.height, d.cpp),
                PixelData::F32(v) => {
                    if base == OutputFormat::RawU16 {
                        return Err(Error::InvalidArgument(
                            "`GpuRawU16` of floating-point data is not supported; use `GpuNormalizedF32`".into(),
                        ));
                    }
                    GpuFrame::from_f32(v, d.width, d.height, d.cpp)
                }
            };
            let simd = if cfg!(feature = "simd") { flashraw_core::simd::detect().name() } else { "scalar" };
            (
                f.with_origin((win.x, win.y)),
                format!("CPU {simd} x{threads} thread{}", if threads == 1 { "" } else { "s" }),
            )
        }
    };
    let (fw, fh) = (frame.window.width, frame.window.height);
    let origin = (win.x, win.y);
    let frame_rect = Rect::new(origin.0, origin.1, fw, fh);
    let translate = |r: Rect| -> Rect {
        r.intersect(&frame_rect)
            .map(|i| Rect::new(i.x - origin.0, i.y - origin.1, i.width, i.height))
            .unwrap_or_default()
    };
    let mut post_info: FrameInfo = info.clone();
    post_info.black_level = black.clone();
    // The standard tone of the display outputs, as the CPU path decides it (`standard_tone`):
    // its curve and, for files with a gain table map, the map placed on the developed frame.
    let standard = opts.output.host_equivalent().rgb_encoding().and_then(|enc| raw.standard_tone(opts, enc));
    let tone_map = standard.as_ref().and_then(|t| output.as_ref().map(|s| t.map(&s.matrix_from_srgb())));
    let rgb_crop = {
        let crop = if opts.crop { translate(info.crop) } else { Rect::full(fw, fh) };
        if crop.is_empty() { Rect::full(fw, fh) } else { crop }
    };
    let gain = opts
        .output
        .host_equivalent()
        .rgb_encoding()
        .and_then(|enc| raw.gain_placement(opts, enc, origin, rgb_crop, post_info.active_area));
    // The highlight reconstruction field, from the sensor data.
    let field = match (&img, rebuilds(opts)) {
        (Some(img), true) => {
            let wb = process::DevelopParams::new(&post_info, opts.demosaic, rgb_crop).wb;
            let field = profiler.time(Stage::Postprocess, || ClipField::new(img, &post_info, origin, wb));
            Some(field.ok_or_else(|| Error::GpuUnavailable("highlight reconstruction of this data".into()))?)
        }
        _ => None,
    };
    live(opts)?;
    let op = match base {
        OutputFormat::RawU16 => GpuOp::Unpack,
        OutputFormat::NormalizedF32 => GpuOp::Normalize,
        OutputFormat::LinearRgbF32
        | OutputFormat::Rgba8
        | OutputFormat::Rgb16
        | OutputFormat::LinearRgb16
        | OutputFormat::LinearRgbF16 => {
            let crop = rgb_crop;
            let params = output.as_ref().expect("RGB output resolved").apply(process::DevelopParams::new(
                &post_info,
                opts.demosaic,
                crop,
            ));
            // AHD on a Bayer mosaic: its own kernels; on other patterns the CPU AHD develops with the
            // edge-aware demosaic, and so does the GPU.
            let ahd = (opts.demosaic == crate::Demosaic::Ahd).then(|| ahd_spec(&post_info, origin)).flatten();
            let edge = if ahd.is_some() {
                ahd
            } else if matches!(opts.demosaic, crate::Demosaic::EdgeAware | crate::Demosaic::Ahd) {
                let size = (fw as usize, fh as usize);
                match (&packed, &img) {
                    (Some(p), _) => {
                        // The kernels unpack on the GPU: unpack the few rows of the noise estimate here.
                        let row_bytes = (p.width as usize * p.bits as usize).div_ceil(8);
                        let mut samples = vec![0u16; p.width as usize];
                        let mut fetch = |y: usize, out: &mut [f32]| {
                            let r = win.y as usize + y;
                            let start = (r * p.row_stride).min(p.data.len());
                            let end = (start + row_bytes).min(p.data.len());
                            flashraw_codecs::packed::unpack_row_scalar(
                                &p.data[start..end],
                                &mut samples,
                                p.bits,
                                p.order,
                            );
                            if let Ok(mut one) = RawImage::new_u16(fw, 1, 1, &flashraw_core::Limits::default()) {
                                one.u16_mut().copy_from_slice(&samples[win.x as usize..win.x as usize + fw as usize]);
                                process::normalizer(&one, &post_info, (win.x, win.y + y as u32)).normalize_row(0, out);
                            }
                        };
                        edge_spec(&post_info, origin, size, params.wb, &mut fetch)
                    }
                    (None, Some(d)) => {
                        let k = process::normalizer(d, &post_info, origin);
                        edge_spec(&post_info, origin, size, params.wb, &mut |y, row| k.normalize_row(y, row))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let dev_output = match base {
                OutputFormat::Rgba8 => DevelopOutput::Rgba8,
                OutputFormat::Rgb16 => DevelopOutput::Rgb16,
                OutputFormat::LinearRgb16 => DevelopOutput::LinearRgb16,
                OutputFormat::LinearRgbF16 => DevelopOutput::LinearRgbF16,
                _ => DevelopOutput::LinearRgbF32,
            };
            let recon = field.as_ref().map(|f| f.gpu());
            // Rebuilt channels keep what is above white.
            let edge = edge.map(|e| flashraw_gpu::EdgeSpec { clip: if recon.is_some() { 1e30 } else { e.clip }, ..e });
            GpuOp::Develop(DevelopSpec {
                recon,
                edge,
                crop,
                half_size: opts.demosaic == crate::Demosaic::HalfSize,
                neutral_highlights: opts.highlights == crate::Highlights::Neutral,
                wb: params.wb,
                cam_to_rgb: params.cam_to_rgb,
                orientation: params.orientation,
                output: dev_output,
                levels: levels.map(|l| [l.scale, l.offset]),
                tone: tone_map.as_ref().map(|t| t.gpu()),
                curve: match &params.curve {
                    crate::OutputCurve::Shared(t) => Some(flashraw_gpu::GpuCurve { lut8: &t.lut8, lut16: &t.lut16 }),
                    _ => None,
                },
            })
        }
        o => return Err(Error::InvalidArgument(format!("{o:?} is not produced by the GPU backend"))),
    };
    // Frames beyond the adapter's buffer limits are processed in bands (tiled).
    live(opts)?;
    // A lens correction develops the camera image of the active area, then resamples it.
    let mut lens_report = None;
    let lens = match (op, active_lens(raw, opts)) {
        (GpuOp::Develop(d), Some(plan)) => {
            let window = crate::opcodes::active_window(info, origin, fw, fh)
                .ok_or_else(|| Error::corrupt("the active area lies outside the sensor"))?;
            let step = if d.half_size { 2.0 } else { 1.0 };
            let on_gpu = crate::lens::on_gpu(&plan, &post_info, window, rgb_crop, step)
                .ok_or_else(|| Error::GpuUnavailable("this lens correction runs on the CPU".into()))?;
            opts.limits.check_output(on_gpu.area.width as u32, on_gpu.area.height as u32)?;
            Some((GpuOp::CameraRgb(DevelopSpec { crop: window.0, ..d }), d, on_gpu))
        }
        (_, None) => {
            // Nothing to correct (or nothing that applies): say so, as the CPU path does.
            if let Some(plan) = raw.corrections(opts)?.plan {
                let mut report = plan.report();
                (report.distortion, report.chromatic_aberration, report.vignetting) = (false, false, false);
                let area = translate(info.active_area);
                report.area = [
                    i64::from(rgb_crop.x) - i64::from(area.x),
                    i64::from(rgb_crop.y) - i64::from(area.y),
                    i64::from(rgb_crop.width),
                    i64::from(rgb_crop.height),
                ];
                lens_report = Some(report);
            }
            None
        }
        _ => None,
    };
    let op = lens.as_ref().map_or(op, |l| l.0);
    // With noise reduction or a gain table map the develop pass delivers linear RGB; the noise
    // reduction pass (which may do no noise reduction) encodes it, applying the gain and then
    // the levels.
    let second = match op {
        GpuOp::Develop(d) if denoises(opts) || gain.is_some() => Some(d),
        _ => None,
    };
    let op = match op {
        GpuOp::Develop(d) if second.is_some() => {
            let levels = if gain.is_some() { None } else { d.levels };
            GpuOp::Develop(DevelopSpec { output: DevelopOutput::LinearRgbF32, tone: None, levels, ..d })
        }
        op => op,
    };
    let mut r = ctx.run(&frame, &post_info, &op).await?;
    live(opts)?;
    if r.timings.compile_ms > 0.0 {
        profiler.record(Stage::GpuCompile, r.timings.compile_ms);
    }
    profiler.record(Stage::GpuUpload, r.timings.upload_ms);
    profiler.record(Stage::GpuCompute, r.timings.compute_ms);
    if let Some((_, finish, c)) = lens {
        let (source, destination) = (lens_gains(&c.source_gains), lens_gains(&c.destination_gains));
        let spec = lens_spec(&c, &source, &destination, Some(finish));
        let (n, outside) = ctx.lens(&r.image, &spec).await?;
        live(opts)?;
        profiler.record(Stage::Postprocess, n.timings.compute_ms);
        let mut report = c.report;
        report.invalid_pixels = outside;
        lens_report = Some(report);
        r = flashraw_gpu::GpuRun {
            kernels: r.kernels,
            image: n.image,
            timings: flashraw_gpu::GpuTimings {
                compute_ms: r.timings.compute_ms + n.timings.compute_ms,
                compile_ms: r.timings.compile_ms + n.timings.compile_ms,
                ..r.timings
            },
        };
    }
    if let Some(d) = second {
        let spec = flashraw_gpu::DenoiseSpec {
            orientation: d.orientation,
            tone: d.tone,
            curve: d.curve,
            gain: gain.as_ref().zip(output.as_ref()).map(|(g, o)| g.gpu(&o.matrix_from_srgb())),
            levels: gain.as_ref().and(d.levels),
            ..crate::denoise::gpu_spec(
                r.image.width(),
                r.image.height(),
                opts.luma_noise_reduction,
                opts.chroma_noise_reduction,
                d.output,
            )
        };
        let n = ctx.denoise(&r.image, &spec).await?;
        live(opts)?;
        profiler.record(Stage::Postprocess, n.timings.compute_ms);
        r = flashraw_gpu::GpuRun {
            kernels: r.kernels,
            image: n.image,
            timings: flashraw_gpu::GpuTimings {
                compute_ms: r.timings.compute_ms + n.timings.compute_ms,
                compile_ms: r.timings.compile_ms + n.timings.compile_ms,
                ..r.timings
            },
        };
    }
    let (width, height) = (r.image.width(), r.image.height());
    // 16-bit RGB outputs are computed as 4-sample pixels and downloaded as 3.
    let rgb16 = matches!(base, OutputFormat::Rgb16 | OutputFormat::LinearRgb16 | OutputFormat::LinearRgbF16);
    let cpp = if rgb16 { 3 } else { r.image.channels() };
    // The Arc only makes frames cheap to clone. On wasm32 WebGPU handles are not Send, but
    // the GPU build is single-threaded there, so nothing crosses threads.
    #[allow(clippy::arc_with_non_send_sync)]
    let data = if resident {
        RawPixelData::Gpu(Arc::new(r.image))
    } else {
        let (px, ms) = r.image.download_rgb_async().await?;
        profiler.record(Stage::GpuDownload, ms);
        match (base, host_data(px)) {
            (OutputFormat::LinearRgbF16, RawPixelData::U16(v)) => RawPixelData::F16(v),
            (_, d) => d,
        }
    };
    let adapter = ctx.info().to_string();
    let mut post = format!("GPU {adapter}");
    if let Some(k) = r.timings.kernel_ms {
        post.push_str(&format!(", kernel {k:.2} ms"));
    }
    if r.timings.bands > 1 {
        post.push_str(&format!(", {} bands", r.timings.bands));
    }
    if let Some(w) = why {
        post.push_str(&format!(" [{w}]"));
    }
    let raw_output = matches!(base, OutputFormat::RawU16 | OutputFormat::NormalizedF32);
    let stats = crate::DecodeStatistics {
        backend: crate::BackendReport {
            decode: decode_backend,
            postprocess: (base != OutputFormat::RawU16 || packed.is_some()).then_some(post),
            simd: if cfg!(feature = "simd") {
                flashraw_core::simd::detect().name().to_string()
            } else {
                "scalar".into()
            },
            threads,
            gpu_adapter: Some(adapter),
            gpu_fallback: None,
        },
        stages: profiler.stages(),
        total_ms: flashraw_core::profile::now_ms() - t0 + raw.parse_ms,
        input_bytes: raw.bytes().len() as u64,
        output_bytes: data.byte_len() as u64,
        opcodes: lists.as_ref().map(|l| l.notes()).unwrap_or_default(),
    };
    Ok(RawFrame {
        width,
        height,
        cpp,
        active_area: if raw_output { translate(info.active_area) } else { Rect::full(width, height) },
        crop: if raw_output { translate(info.crop) } else { Rect::full(width, height) },
        origin,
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
        black_level: black,
        white_level: info.white_level.clone(),
        white_balance: info.white_balance,
        white_balance_applied: info.white_balance_applied,
        // Any other balance than the camera's runs on the CPU.
        white_balance_ignored: None,
        color_matrices: info.color_matrices.clone(),
        orientation: if base.applies_orientation() { Orientation::Normal } else { info.orientation },
        metadata: raw.metadata().clone(),
        stats,
        warnings: dctx.take_warnings(),
        source: crate::FrameSource::Sensor,
        opcodes: lists.map(|l| l.into_status()).unwrap_or_default(),
        color_space: output.as_ref().map_or(crate::ColorSpace::Srgb, |o| o.color_space),
        icc: output.as_ref().and_then(|o| o.profile_for(opts.output)),
        tone_hint: raw.tone_hint(opts),
        lens_correction: lens_report,
    })
}

impl RawFrame {
    /// The GPU-resident image, for `OutputFormat::Gpu*` outputs.
    pub fn as_gpu(&self) -> Option<&Arc<GpuImage>> {
        match &self.data {
            RawPixelData::Gpu(g) => Some(g),
            _ => None,
        }
    }

    /// Copy of this frame with GPU-resident data downloaded to host memory (output
    /// format switched to the host equivalent). Host frames are returned as-is.
    pub async fn download_async(&self) -> Result<RawFrame> {
        let RawPixelData::Gpu(g) = &self.data else { return Ok(self.clone()) };
        let (px, ms) = g.download_async().await?;
        let mut f = self.clone();
        f.data = host_data(px);
        f.output = self.output.host_equivalent();
        f.stats.stages.push((Stage::GpuDownload, ms));
        f.stats.total_ms += ms;
        f.stats.output_bytes = f.data.byte_len() as u64;
        Ok(f)
    }

    /// Blocking [`RawFrame::download_async`] (native only).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn download(&self) -> Result<RawFrame> {
        flashraw_gpu::block_on(self.download_async())
    }
}

/// Measured CPU throughputs (same kernels as the CPU decode path), cached per thread count.
pub fn cpu_costs() -> CpuCosts {
    static CACHE: OnceLock<Mutex<Vec<(usize, CpuCosts)>>> = OnceLock::new();
    let threads = flashraw_core::par::threads();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(c) = cache.lock().ok().and_then(|c| c.iter().find(|(t, _)| *t == threads).map(|(_, c)| *c)) {
        return c;
    }
    let c = measure_cpu();
    if let Ok(mut v) = cache.lock() {
        v.push((threads, c));
    }
    c
}

fn measure_cpu() -> CpuCosts {
    use flashraw_codecs::packed::{PackedLayout, unpack};
    const W: usize = 2048;
    const H: usize = 1024;
    let parallel = flashraw_core::par::threads() > 1;
    let layout = PackedLayout::tight(W, H, 12, flashraw_core::PackOrder::MsbBytes);
    let src: Vec<u8> = (0..layout.row_stride * H).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let best = |f: &mut dyn FnMut()| {
        let mut b = f64::MAX;
        for _ in 0..3 {
            let t = flashraw_core::profile::now_ms();
            f();
            b = b.min(flashraw_core::profile::now_ms() - t);
        }
        b.max(1e-3)
    };
    let mut img = match RawImage::new_u16(W as u32, H as u32, 1, &flashraw_core::Limits::default()) {
        Ok(i) => i,
        Err(_) => {
            return CpuCosts {
                unpack_px_per_ms: 1e6,
                develop_px_per_ms: 1e5,
                develop_half_px_per_ms: 2e5,
                normalize_px_per_ms: 5e5,
            };
        }
    };
    let t_unpack = best(&mut || {
        let _ = unpack(&src, layout, img.u16_mut(), W, parallel, cfg!(feature = "simd"), true);
    });
    let mut info = FrameInfo::new(W as u32, H as u32, 12);
    info.cfa = Some(flashraw_core::CfaPattern::RGGB);
    info.black_level = flashraw_core::BlackLevel::uniform(64.0);
    let params = process::DevelopParams::new(&info, crate::Demosaic::Bilinear, Rect::full(W as u32, H as u32));
    let t_dev = best(&mut || {
        let _ = process::develop_rgba8(&img, &info, (0, 0), &params, parallel);
    });
    let half = process::DevelopParams::new(&info, crate::Demosaic::HalfSize, Rect::full(W as u32, H as u32));
    let t_half = best(&mut || {
        let _ = process::develop_rgba8(&img, &info, (0, 0), &half, parallel);
    });
    let t_norm = best(&mut || {
        let _ = process::normalize(&img, &info, (0, 0), parallel);
    });
    let px = (W * H) as f64;
    CpuCosts {
        unpack_px_per_ms: px / t_unpack,
        develop_px_per_ms: px / t_dev,
        develop_half_px_per_ms: px / t_half,
        normalize_px_per_ms: px / t_norm,
    }
}
