//! CPU-vs-GPU backend selection.
//!
//! The decision compares *estimated* end-to-end times built from measured
//! throughputs: a one-time GPU micro-benchmark ([`GpuCalibration`], cached per
//! context) and CPU throughputs supplied by the caller ([`CpuCosts`], measured by
//! the `flashraw` facade the same way). Hard rules come first: software adapters are
//! never auto-selected, tiny frames stay on the CPU, and outputs that need no
//! processing never go through the GPU.

use crate::context::{AdapterClass, GpuContext};
use crate::run::{DevelopOutput, DevelopSpec, GpuFrame, GpuOp};
use flashraw_core::{CfaPattern, FrameInfo, Orientation, PackOrder, Rect, Result};
use std::sync::Arc;

/// Measured GPU characteristics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuCalibration {
    /// Host → device bandwidth, bytes per ms.
    pub upload_bytes_per_ms: f64,
    /// Device → host bandwidth, bytes per ms.
    pub download_bytes_per_ms: f64,
    /// Fused develop (packed input → RGBA8), pixels per ms.
    pub develop_px_per_ms: f64,
    /// Half-size (2x2 superpixel) develop, *input* samples per ms.
    pub develop_half_px_per_ms: f64,
    /// Unpack kernel, samples per ms.
    pub unpack_px_per_ms: f64,
    /// Normalise kernel, samples per ms.
    pub normalize_px_per_ms: f64,
    /// Fixed cost per run (submissions, synchronisation, allocations), ms.
    pub overhead_ms: f64,
    /// Extra cost of each additional band when a frame is tiled (submission, bind
    /// group, halo rows, lost overlap), ms.
    pub band_overhead_ms: f64,
    /// True when measured; false for the static defaults.
    pub measured: bool,
}

impl GpuCalibration {
    /// Conservative static defaults per adapter class (used when calibration is
    /// disabled with `FLASHRAW_GPU_CALIBRATION=static`).
    pub fn defaults(class: AdapterClass) -> Self {
        let (up, down, dev, unp, ovh) = match class {
            AdapterClass::Discrete => (10e6, 8e6, 4e6, 10e6, 1.0),
            AdapterClass::Integrated => (8e6, 8e6, 1e6, 3e6, 1.0),
            _ => (3e6, 3e6, 0.2e6, 0.5e6, 2.0),
        };
        GpuCalibration {
            upload_bytes_per_ms: up,
            download_bytes_per_ms: down,
            develop_px_per_ms: dev,
            develop_half_px_per_ms: dev * 2.0,
            unpack_px_per_ms: unp,
            normalize_px_per_ms: unp,
            overhead_ms: ovh,
            band_overhead_ms: ovh * 0.25,
            measured: false,
        }
    }
}

/// CPU throughputs (pixels per ms with all threads) for the same operations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuCosts {
    /// Packed unpack (SIMD), samples per ms.
    pub unpack_px_per_ms: f64,
    /// Fused develop + RGBA8 encode (bilinear), output pixels per ms.
    pub develop_px_per_ms: f64,
    /// Half-size develop + RGBA8 encode, *input* samples per ms.
    pub develop_half_px_per_ms: f64,
    /// Normalisation, samples per ms.
    pub normalize_px_per_ms: f64,
}

/// What the caller wants produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkOutput {
    RawU16,
    Normalized,
    /// Developed RGB with this many output bytes per pixel (4 for RGBA8, 12 for f32 RGB).
    Rgb {
        bytes_per_px: u32,
        half_size: bool,
    },
}

/// Description of one decode for the cost model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Workload {
    /// Samples in the frame.
    pub samples: u64,
    /// Bytes uploaded on the GPU path (packed payload or u16 samples).
    pub upload_bytes: u64,
    /// The payload is bit-packed (GPU can unpack it; otherwise the CPU decodes first).
    pub packed: bool,
    pub output: WorkOutput,
    /// The result stays on the GPU (no download).
    pub resident: bool,
    /// Bands the frame is processed in on this device (1 = fits one storage binding;
    /// see [`GpuContext::estimate_bands`]).
    pub bands: u32,
    /// The edge-aware demosaic instead of the bilinear one (RGB outputs).
    pub edge_aware: bool,
    /// The AHD demosaic instead of the bilinear one (RGB outputs).
    pub ahd: bool,
    /// Luma noise reduction (RGB outputs).
    pub denoise_luma: bool,
    /// Chroma noise reduction (RGB outputs).
    pub denoise_chroma: bool,
    /// The lens correction resamples the developed image (RGB outputs).
    pub lens: bool,
    /// Work items per ms this device reached on [`Workload::algorithm`] in earlier decodes
    /// ([`GpuContext::observed_px_per_ms`]); replaces the estimate from the calibration.
    pub observed_gpu_px_per_ms: Option<f64>,
}

impl Workload {
    /// The kernel that does most of the work.
    pub fn algorithm(&self) -> Algorithm {
        match self.output {
            WorkOutput::RawU16 => Algorithm::Unpack,
            WorkOutput::Normalized => Algorithm::Normalize,
            WorkOutput::Rgb { half_size: true, .. } => Algorithm::HalfSize,
            WorkOutput::Rgb { .. } if self.ahd => Algorithm::Ahd,
            WorkOutput::Rgb { .. } if self.edge_aware => Algorithm::EdgeAware,
            WorkOutput::Rgb { .. } => Algorithm::Bilinear,
        }
    }

    /// Bytes of the result.
    pub fn output_bytes(&self) -> u64 {
        match self.output {
            WorkOutput::RawU16 => self.samples * 2,
            WorkOutput::Normalized => self.samples * 4,
            WorkOutput::Rgb { bytes_per_px, half_size } => {
                (if half_size { self.samples / 4 } else { self.samples }) * bytes_per_px as u64
            }
        }
    }
}

/// Outcome of [`decide`].
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub use_gpu: bool,
    pub reason: String,
    pub est_cpu_ms: f64,
    pub est_gpu_ms: f64,
}

/// Cost of the edge-aware demosaic relative to the bilinear one, for the develop step alone: on
/// the CPU (measured 4.4x to 9.2x: Apple M1 Ultra, X-Trans and Bayer; 3.7x to 5.5x on x86-64) and
/// on the GPU (measured 6.2x to 6.3x on an Apple M1 Ultra, kernel time). Rounded; only the
/// CPU/GPU ratio matters.
pub const EDGE_CPU_FACTOR: f64 = 5.0;
pub const EDGE_GPU_FACTOR: f64 = 6.0;
/// The same for the AHD demosaic: on the CPU 2.3x (x86-64, 45 MP Bayer, develop to RGBA8 on one
/// thread), on the GPU 5.2x (Apple M1 Ultra, 24 MP Bayer, kernel time 26 ms against 5 ms).
pub const AHD_CPU_FACTOR: f64 = 2.3;
pub const AHD_GPU_FACTOR: f64 = 5.0;

/// Cost of the luma and of the chroma noise reduction (strength 0.5) per developed pixel,
/// relative to the bilinear develop step: on the CPU 6.9 and 8.4 (Apple M1 Ultra; 14 and 20 on
/// x86-64 with AVX2), on the GPU 12 and 13.5 times the develop kernel (Apple M1 Ultra, wall time
/// of the noise reduction against the calibrated kernel throughput). The CPU figures are the
/// low end, so the GPU is chosen only where it is measurably faster.
pub const DENOISE_LUMA_CPU_FACTOR: f64 = 6.9;
pub const DENOISE_CHROMA_CPU_FACTOR: f64 = 8.4;
pub const DENOISE_LUMA_GPU_FACTOR: f64 = 12.0;
pub const DENOISE_CHROMA_GPU_FACTOR: f64 = 13.5;
/// Fixed cost of the GPU noise reduction: the read-back of the noise estimate and the noise
/// models computed on the CPU (measured 5 to 6 ms on an Apple M1 Ultra), ms.
pub const DENOISE_GPU_OVERHEAD_MS: f64 = 8.0;

/// Cost of a lens correction (resampling the camera image) per developed pixel, relative to the
/// bilinear develop step, on top of the demosaic. Measured on an Apple M1 Ultra with 12 and
/// 20 MP DNG warps: 5 to 6 ms per megapixel on its 20 threads, 0.7 to 1.1 ms on its GPU.
pub const LENS_CPU_FACTOR: f64 = 6.5;
pub const LENS_GPU_FACTOR: f64 = 4.0;

/// The kernels whose speed differs enough to be measured and planned for separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Algorithm {
    Unpack,
    Normalize,
    /// The fused develop with the bilinear demosaic.
    Bilinear,
    HalfSize,
    EdgeAware,
    Ahd,
    /// The lens correction's resampling.
    Lens,
}

impl Algorithm {
    pub(crate) fn of(op: &GpuOp<'_>) -> Self {
        match op {
            GpuOp::Unpack => Algorithm::Unpack,
            GpuOp::Normalize => Algorithm::Normalize,
            GpuOp::Develop(d) | GpuOp::CameraRgb(d) if d.half_size => Algorithm::HalfSize,
            GpuOp::Develop(d) | GpuOp::CameraRgb(d) => match &d.edge {
                Some(e) if e.ahd => Algorithm::Ahd,
                Some(_) => Algorithm::EdgeAware,
                None => Algorithm::Bilinear,
            },
        }
    }

    /// Kernel time per work item relative to the bilinear develop.
    pub fn relative_cost(self) -> f64 {
        match self {
            Algorithm::Unpack => 0.3,
            Algorithm::Normalize => 0.4,
            Algorithm::Bilinear => 1.0,
            Algorithm::HalfSize => 0.5,
            Algorithm::EdgeAware => EDGE_GPU_FACTOR,
            Algorithm::Ahd => AHD_GPU_FACTOR,
            Algorithm::Lens => 4.0,
        }
    }
}

/// A device developing fewer pixels per ms than this in the probe is not calibrated further:
/// a recent CPU develops several times as many.
pub const PROBE_SLOW_PX_PER_MS: f64 = 50_000.0;

/// Frames below this size stay on the CPU (fixed GPU overheads dominate).
pub const MIN_GPU_SAMPLES: u64 = 2_000_000;
/// The GPU must win by this factor (estimates are noisy; CPU is the safer default).
pub const GPU_MARGIN: f64 = 0.85;

/// Estimate CPU and GPU times and choose.
pub fn decide(class: AdapterClass, gpu: &GpuCalibration, cpu: &CpuCosts, w: &Workload) -> Decision {
    let out_px = match w.output {
        WorkOutput::Rgb { half_size: true, .. } => w.samples / 4,
        _ => w.samples,
    };
    let (cpu_ms, gpu_kernel_ms, out_bytes) = match w.output {
        WorkOutput::RawU16 => {
            let c = if w.packed { w.samples as f64 / cpu.unpack_px_per_ms } else { 0.0 };
            (c, w.samples as f64 / gpu.unpack_px_per_ms, w.samples * 2)
        }
        WorkOutput::Normalized => (
            w.samples as f64 / cpu.normalize_px_per_ms
                + if w.packed { w.samples as f64 / cpu.unpack_px_per_ms } else { 0.0 },
            w.samples as f64 / gpu.normalize_px_per_ms,
            w.samples * 4,
        ),
        WorkOutput::Rgb { bytes_per_px, half_size } => {
            let unpack = if w.packed { w.samples as f64 / cpu.unpack_px_per_ms } else { 0.0 };
            let (c, g) = if half_size {
                (w.samples as f64 / cpu.develop_half_px_per_ms, w.samples as f64 / gpu.develop_half_px_per_ms)
            } else if w.edge_aware || w.ahd {
                let (fc, fg) =
                    if w.ahd { (AHD_CPU_FACTOR, AHD_GPU_FACTOR) } else { (EDGE_CPU_FACTOR, EDGE_GPU_FACTOR) };
                (out_px as f64 / cpu.develop_px_per_ms * fc, w.samples as f64 / gpu.develop_px_per_ms * fg)
            } else {
                (out_px as f64 / cpu.develop_px_per_ms, w.samples as f64 / gpu.develop_px_per_ms)
            };
            // The noise reduction works on the developed pixels.
            let (dc, dg) = denoise_factors(w);
            let nr_cpu = out_px as f64 / cpu.develop_px_per_ms * dc;
            let (lc, lg) = if w.lens { (LENS_CPU_FACTOR, LENS_GPU_FACTOR) } else { (0.0, 0.0) };
            let g = w.observed_gpu_px_per_ms.map_or(g, |v| w.samples as f64 / v.max(1e-3));
            let nr_gpu =
                out_px as f64 / gpu.develop_px_per_ms * dg + if dg > 0.0 { DENOISE_GPU_OVERHEAD_MS } else { 0.0 };
            let lens_cpu = out_px as f64 / cpu.develop_px_per_ms * lc;
            let lens_gpu = out_px as f64 / gpu.develop_px_per_ms * lg;
            (c + unpack + nr_cpu + lens_cpu, g + nr_gpu + lens_gpu, out_px * bytes_per_px as u64)
        }
    };
    let download_ms = if w.resident { 0.0 } else { out_bytes as f64 / gpu.download_bytes_per_ms };
    // Tiled frames pay a per-band cost; halo rows add ~2 rows of upload per band.
    let extra_bands = w.bands.max(1) as f64 - 1.0;
    let gpu_ms = gpu.overhead_ms
        + extra_bands * gpu.band_overhead_ms
        + w.upload_bytes as f64 / gpu.upload_bytes_per_ms
        + gpu_kernel_ms
        + download_ms;
    let mk = |use_gpu: bool, reason: String| Decision { use_gpu, reason, est_cpu_ms: cpu_ms, est_gpu_ms: gpu_ms };
    if class == AdapterClass::Software {
        return mk(false, "software adapter".into());
    }
    if w.resident {
        return mk(true, "GPU-resident output requested".into());
    }
    if w.output == WorkOutput::RawU16 && !w.packed {
        return mk(false, "raw output of an entropy-coded payload needs no GPU work".into());
    }
    if w.samples < MIN_GPU_SAMPLES {
        return mk(false, format!("small frame ({:.1} MP)", w.samples as f64 / 1e6));
    }
    if gpu_ms < cpu_ms * GPU_MARGIN {
        mk(true, format!("estimated GPU {gpu_ms:.1} ms < CPU {cpu_ms:.1} ms"))
    } else {
        mk(false, format!("estimated CPU {cpu_ms:.1} ms <= GPU {gpu_ms:.1} ms"))
    }
}

/// Factors of the noise reduction of `w` on the CPU and the GPU (0 without it).
fn denoise_factors(w: &Workload) -> (f64, f64) {
    let (mut c, mut g) = (0.0, 0.0);
    if w.denoise_luma {
        c += DENOISE_LUMA_CPU_FACTOR;
        g += DENOISE_LUMA_GPU_FACTOR;
    }
    if w.denoise_chroma {
        c += DENOISE_CHROMA_CPU_FACTOR;
        g += DENOISE_CHROMA_GPU_FACTOR;
    }
    (c, g)
}

fn calibration_disabled() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var("FLASHRAW_GPU_CALIBRATION").map(|v| v.eq_ignore_ascii_case("static")).unwrap_or(false)
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

impl GpuContext {
    /// Measured characteristics of this device (one-time micro-benchmark, ~2048x2048
    /// synthetic frame; cached). Returns static defaults if the benchmark fails or
    /// `FLASHRAW_GPU_CALIBRATION=static`.
    pub async fn calibration(self: &Arc<Self>) -> GpuCalibration {
        if let Some(c) = self.calibration.get() {
            return *c;
        }
        let c = if calibration_disabled() {
            GpuCalibration::defaults(self.info.class)
        } else {
            self.measure().await.unwrap_or_else(|_| GpuCalibration::defaults(self.info.class))
        };
        *self.calibration.get_or_init(|| c)
    }

    /// The calibration if it has already been measured (never runs the benchmark).
    pub fn cached_calibration(&self) -> Option<GpuCalibration> {
        self.calibration.get().copied()
    }

    /// Work items per ms this device reached on `a` in the frames it has run (`None` before the
    /// first one large enough to say something).
    pub fn observed_px_per_ms(&self, a: Algorithm) -> Option<f64> {
        self.observed.lock().unwrap_or_else(|e| e.into_inner()).get(&a).copied()
    }

    /// Record the speed of one run of `a` over `px` work items.
    pub(crate) fn observe(&self, a: Algorithm, px: u64, kernel_ms: f64) {
        // Small frames and very short runs measure overheads, not the kernel.
        if px < 1 << 20 || kernel_ms < 0.2 {
            return;
        }
        let v = px as f64 / kernel_ms;
        let mut m = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(a).and_modify(|o| *o = 0.5 * *o + 0.5 * v).or_insert(v);
    }

    /// Work items of `a` that one submission should hold to stay near the submission target:
    /// from the observed speed, else the calibration, else a default for the adapter class
    /// that is deliberately low where the adapter is unknown.
    pub(crate) fn submission_pixels(&self, a: Algorithm) -> u64 {
        let speed = self.observed_px_per_ms(a).unwrap_or_else(|| {
            let g = self.cached_calibration().unwrap_or_else(|| GpuCalibration::defaults(self.info.class));
            g.develop_px_per_ms / a.relative_cost()
        });
        (speed * self.submission_target_ms() as f64).max(1.0) as u64
    }

    /// Blocking [`GpuContext::calibration`] (native only).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn calibration_blocking(self: &Arc<Self>) -> GpuCalibration {
        pollster::block_on(self.calibration())
    }

    /// Develop speed on a 512x512 frame (pixels per ms), after one run that pays for the
    /// pipelines. `data` holds at least 512 rows of 12-bit packed samples.
    async fn probe(self: &Arc<Self>, data: &[u8], dev: &GpuOp<'_>) -> Result<f64> {
        const S: u32 = 512;
        let stride = (S * 12 / 8) as usize;
        let payload = flashraw_core::PackedPayload {
            data: &data[..stride * S as usize],
            width: S,
            height: S,
            bits: 12,
            order: PackOrder::MsbBytes,
            row_stride: stride,
        };
        let frame = GpuFrame::from_packed(&payload);
        let mut info = FrameInfo::new(S, S, 12);
        info.cfa = Some(CfaPattern::RGGB);
        let GpuOp::Develop(spec) = dev else { unreachable!("the probe develops") };
        let spec = GpuOp::Develop(DevelopSpec { crop: Rect::full(S, S), ..*spec });
        drop(self.run(&frame, &info, &spec).await?);
        let r = self.run(&frame, &info, &spec).await?;
        let ms = r.timings.kernel_ms.unwrap_or(r.timings.compute_ms);
        Ok((S * S) as f64 / ms.max(1e-3))
    }

    async fn measure(self: &Arc<Self>) -> Result<GpuCalibration> {
        const W: u32 = 2048;
        const H: u32 = 2048;
        let bits = 12u32;
        let stride = (W * bits / 8) as usize;
        let data: Vec<u8> = (0..stride * H as usize).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let payload = flashraw_core::PackedPayload {
            data: &data,
            width: W,
            height: H,
            bits,
            order: PackOrder::MsbBytes,
            row_stride: stride,
        };
        let frame = GpuFrame::from_packed(&payload);
        let mut info = FrameInfo::new(W, H, bits as u8);
        info.cfa = Some(CfaPattern::RGGB);
        let dev = GpuOp::Develop(DevelopSpec {
            crop: Rect::full(W, H),
            neutral_highlights: false,
            half_size: false,
            wb: [2.0, 1.0, 1.5, 1.0],
            cam_to_rgb: [[1.6, -0.4, -0.2], [-0.2, 1.4, -0.2], [0.0, -0.5, 1.5]],
            curve: None,
            tone: None,
            orientation: Orientation::Normal,
            output: DevelopOutput::Rgba8,
            levels: None,
            edge: None,
            recon: None,
        });
        // A small probe first: a device that is slow here is not worth the larger runs (on a
        // software adapter they take seconds), and `decide` only needs to know that it is slow.
        let probe = self.probe(&data, &dev).await?;
        if probe < PROBE_SLOW_PX_PER_MS {
            return Ok(GpuCalibration {
                develop_px_per_ms: probe,
                develop_half_px_per_ms: probe * 2.0,
                unpack_px_per_ms: probe * 3.0,
                normalize_px_per_ms: probe * 2.5,
                measured: true,
                ..GpuCalibration::defaults(AdapterClass::Unknown)
            });
        }
        // Warm-up compiles the pipelines and faults in allocations.
        let warm = self.run(&frame, &info, &dev).await?;
        drop(warm);
        // Transfer = host copy + everything in the compute wall that is not kernel time
        // (device copies on discrete GPUs, synchronisation).
        let transfer =
            |t: &crate::run::GpuTimings| t.upload_ms + (t.compute_ms - t.kernel_ms.unwrap_or(t.compute_ms)).max(0.0);
        let mut best = (f64::MAX, f64::MAX, f64::MAX);
        let mut wall_1 = f64::MAX;
        for _ in 0..2 {
            let r = self.run(&frame, &info, &dev).await?;
            let (_, dl) = r.image.download_async().await?;
            let k = r.timings.kernel_ms.unwrap_or(r.timings.compute_ms);
            best.0 = best.0.min(transfer(&r.timings));
            best.1 = best.1.min(k);
            best.2 = best.2.min(dl);
            wall_1 = wall_1.min(r.timings.upload_ms + r.timings.compute_ms);
        }
        // Per-band cost: the same frame in 8 bands (256 developed rows each).
        let band_budget = Some(W as u64 * 4 * 256 + 4096);
        let _ = self.run_banded(&frame, &info, &dev, band_budget).await?;
        let mut wall_8 = f64::MAX;
        let mut bands = 1;
        for _ in 0..2 {
            let r = self.run_banded(&frame, &info, &dev, band_budget).await?;
            wall_8 = wall_8.min(r.timings.upload_ms + r.timings.compute_ms);
            bands = r.timings.bands;
        }
        let band_overhead = if bands > 1 { ((wall_8 - wall_1) / (bands - 1) as f64).max(0.0) } else { 0.0 };
        let (frame, info) = (&frame, &info);
        let kernel_time = |op: GpuOp<'static>| async move {
            let _ = self.run(frame, info, &op).await?; // warm-up
            let mut t = f64::MAX;
            for _ in 0..2 {
                let r = self.run(frame, info, &op).await?;
                t = t.min(r.timings.kernel_ms.unwrap_or(r.timings.compute_ms));
            }
            Ok::<f64, flashraw_core::Error>(t)
        };
        let unpack = kernel_time(GpuOp::Unpack).await?;
        let normalize = kernel_time(GpuOp::Normalize).await?;
        let GpuOp::Develop(spec) = dev else { unreachable!() };
        let half = kernel_time(GpuOp::Develop(DevelopSpec { half_size: true, ..spec })).await?;
        // Upload bandwidth from two sizes (separates the fixed per-upload cost).
        let big: Vec<u8> = data.iter().cycle().take(data.len() * 4).copied().collect();
        let big_payload = flashraw_core::PackedPayload { data: &big, height: H * 4, ..payload };
        let big_frame = GpuFrame::from_packed(&big_payload);
        let big_info = FrameInfo::new(W, H * 4, bits as u8);
        let mut up_big = f64::MAX;
        for _ in 0..3 {
            let r = self.run(&big_frame, &big_info, &GpuOp::Unpack).await?;
            up_big = up_big.min(transfer(&r.timings));
        }
        let upload_bw = (big.len() - data.len()) as f64 / (up_big - best.0).max(1e-2);
        let upload_bw = upload_bw.min(big.len() as f64 / up_big.max(1e-3) * 4.0);
        let upload_fixed = (best.0 - data.len() as f64 / upload_bw).max(0.0);
        let px = (W * H) as f64;
        Ok(GpuCalibration {
            upload_bytes_per_ms: upload_bw,
            download_bytes_per_ms: px * 4.0 / best.2.max(1e-3),
            develop_px_per_ms: px / best.1.max(1e-3),
            develop_half_px_per_ms: px / half.max(1e-3),
            unpack_px_per_ms: px / unpack.max(1e-3),
            normalize_px_per_ms: px / normalize.max(1e-3),
            overhead_ms: upload_fixed + 0.2,
            band_overhead_ms: band_overhead,
            measured: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu() -> CpuCosts {
        CpuCosts {
            unpack_px_per_ms: 2e6,
            develop_px_per_ms: 0.3e6,
            develop_half_px_per_ms: 0.5e6,
            normalize_px_per_ms: 1e6,
        }
    }

    fn work(output: WorkOutput, packed: bool, mp: f64) -> Workload {
        let samples = (mp * 1e6) as u64;
        Workload {
            samples,
            upload_bytes: samples * 14 / 8,
            packed,
            output,
            resident: false,
            bands: 1,
            edge_aware: false,
            ahd: false,
            denoise_luma: false,
            denoise_chroma: false,
            lens: false,
            observed_gpu_px_per_ms: None,
        }
    }

    #[test]
    fn software_never_auto() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let d = decide(
            AdapterClass::Software,
            &g,
            &cpu(),
            &work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 45.0),
        );
        assert!(!d.use_gpu);
    }

    #[test]
    fn small_frames_stay_on_cpu() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let d = decide(
            AdapterClass::Discrete,
            &g,
            &cpu(),
            &work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 1.0),
        );
        assert!(!d.use_gpu);
    }

    #[test]
    fn raw_entropy_coded_stays_on_cpu() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let d = decide(AdapterClass::Discrete, &g, &cpu(), &work(WorkOutput::RawU16, false, 45.0));
        assert!(!d.use_gpu);
    }

    #[test]
    fn large_rgb_on_fast_gpu() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let d = decide(
            AdapterClass::Discrete,
            &g,
            &cpu(),
            &work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 45.0),
        );
        assert!(d.use_gpu, "{d:?}");
        // A much faster CPU flips the decision.
        let fast = CpuCosts {
            unpack_px_per_ms: 20e6,
            develop_px_per_ms: 10e6,
            develop_half_px_per_ms: 20e6,
            normalize_px_per_ms: 20e6,
        };
        let d = decide(
            AdapterClass::Discrete,
            &g,
            &fast,
            &work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 45.0),
        );
        assert!(!d.use_gpu, "{d:?}");
    }

    #[test]
    fn edge_aware_costs_more_on_both_sides() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let w = work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 45.0);
        let plain = decide(AdapterClass::Discrete, &g, &cpu(), &w);
        let edge = decide(AdapterClass::Discrete, &g, &cpu(), &Workload { edge_aware: true, ..w });
        assert!(edge.est_cpu_ms > plain.est_cpu_ms * 1.5, "{edge:?} {plain:?}");
        assert!(edge.est_gpu_ms > plain.est_gpu_ms, "{edge:?} {plain:?}");
    }

    #[test]
    fn tiled_frames_cost_more_but_still_use_the_gpu() {
        let g = GpuCalibration::defaults(AdapterClass::Discrete);
        let w = work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 150.0);
        let one = decide(AdapterClass::Discrete, &g, &cpu(), &w);
        let tiled = decide(AdapterClass::Discrete, &g, &cpu(), &Workload { bands: 5, ..w });
        assert!(tiled.use_gpu, "{tiled:?}");
        assert!((tiled.est_gpu_ms - one.est_gpu_ms - 4.0 * g.band_overhead_ms).abs() < 1e-9);
    }

    #[test]
    fn noise_reduction_favours_a_gpu_that_develops_faster() {
        // The calibration of an Apple M1 Ultra (develop kernel 3.8 Mpx/ms, CPU 1.0 Mpx/ms).
        let g = GpuCalibration { develop_px_per_ms: 3.8e6, ..GpuCalibration::defaults(AdapterClass::Integrated) };
        let c = CpuCosts { develop_px_per_ms: 1.0e6, ..cpu() };
        let w = work(WorkOutput::Rgb { bytes_per_px: 8, half_size: false }, false, 24.0);
        let plain = decide(AdapterClass::Integrated, &g, &c, &w);
        let nr = decide(AdapterClass::Integrated, &g, &c, &Workload { denoise_luma: true, denoise_chroma: true, ..w });
        assert!(nr.use_gpu, "{nr:?}");
        assert!(nr.est_cpu_ms - plain.est_cpu_ms > 300.0, "{nr:?} {plain:?}");
        // A GPU that develops no faster than the CPU leaves it there.
        let slow = GpuCalibration { develop_px_per_ms: 1.0e6, ..g };
        let nr = decide(AdapterClass::Integrated, &slow, &c, &Workload { denoise_luma: true, ..w });
        assert!(!nr.use_gpu, "{nr:?}");
    }

    #[test]
    fn a_lens_correction_moves_a_marginal_frame_to_the_gpu() {
        // An Apple M1 Ultra: the plain develop stays on the CPU, the corrected one does not.
        let g = GpuCalibration { develop_px_per_ms: 3.8e6, ..GpuCalibration::defaults(AdapterClass::Integrated) };
        let c = CpuCosts { develop_px_per_ms: 1.23e6, ..cpu() };
        let w = work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, false, 12.0);
        let plain = decide(AdapterClass::Integrated, &g, &c, &w);
        let lens = decide(AdapterClass::Integrated, &g, &c, &Workload { lens: true, ..w });
        assert!(!plain.use_gpu && lens.use_gpu, "{plain:?} {lens:?}");
        assert!(lens.est_cpu_ms - plain.est_cpu_ms > 20.0, "{lens:?} {plain:?}");
    }

    #[test]
    fn resident_output_forces_gpu() {
        let g = GpuCalibration::defaults(AdapterClass::Integrated);
        let mut w = work(WorkOutput::Rgb { bytes_per_px: 4, half_size: false }, true, 0.5);
        w.resident = true;
        assert!(decide(AdapterClass::Integrated, &g, &cpu(), &w).use_gpu);
    }
}
