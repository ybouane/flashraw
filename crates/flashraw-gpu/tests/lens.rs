//! The GPU lens correction against the CPU one, on synthetic DNGs with warp and vignetting
//! opcodes. Runs on any adapter, software ones included; skipped without one.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

#[path = "../../flashraw/tests/common/synthetic.rs"]
mod synthetic;

use flashraw::lens::{LensCorrectionOptions, LensCrop, Resampling};
use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, Highlights, OutputFormat, RawFrame};
use synthetic::dng_with;

const W: u32 = 256;
const H: u32 = 192;

fn doubles(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_bits().to_be_bytes()).collect()
}

/// Optional opcodes: what the lens options govern.
fn opcode_list(ops: &[(u32, Vec<u8>)]) -> (u16, u16, u32, Vec<u8>) {
    list_with_flags(ops, 1)
}

fn list_with_flags(ops: &[(u32, Vec<u8>)], flags: u32) -> (u16, u16, u32, Vec<u8>) {
    let mut list = (ops.len() as u32).to_be_bytes().to_vec();
    for (id, body) in ops {
        for v in [*id, 0x0103_0000, flags, body.len() as u32] {
            list.extend(v.to_be_bytes());
        }
        list.extend(body);
    }
    (0xC74E, 7, list.len() as u32, list)
}

fn warp(k: [[f64; 4]; 3]) -> (u32, Vec<u8>) {
    let mut body = 3u32.to_be_bytes().to_vec();
    for plane in k {
        body.extend(doubles(&plane));
        body.extend(doubles(&[0.0, 0.0]));
    }
    body.extend(doubles(&[0.5, 0.5]));
    (1, body)
}

fn vignette(k0: f64) -> (u32, Vec<u8>) {
    (3, doubles(&[k0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]))
}

fn file(ops: &[(u32, Vec<u8>)], orientation: u16) -> Vec<u8> {
    let tag = (0x0112, 3u16, 1u32, orientation.to_le_bytes().to_vec());
    // AsShotNeutral: a white balance far from 1, which every demosaic has to apply.
    let neutral: Vec<u8> = [47u32, 100, 100, 100, 53, 100].iter().flat_map(|v| v.to_le_bytes()).collect();
    dng_with(W, H, 2, &[0, 1, 1, 2], 3.0, &[tag, (0xC628, 5, 3, neutral), opcode_list(ops)])
}

/// The tests share the process's GPU context (one of them caps its limits): one at a time.
static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn available() -> Option<std::sync::MutexGuard<'static, ()>> {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu lens", "no GPU adapter");
        return None;
    }
    Some(GPU.lock().unwrap_or_else(|e| e.into_inner()))
}

fn decode(raw: &FlashRaw<'_>, o: &DecodeOptions, backend: Backend) -> RawFrame {
    let o = DecodeOptions { backend, allow_software_gpu: backend == Backend::Gpu, ..o.clone() };
    let f = raw.decode(o).unwrap();
    assert_eq!(f.stats.backend.gpu_adapter.is_some(), backend == Backend::Gpu, "backend");
    f
}

/// Both backends, same size and report, and pixels within rounding of each other.
fn compare(raw: &FlashRaw<'_>, o: &DecodeOptions, what: &str) {
    let a = decode(raw, o, Backend::Cpu);
    let b = decode(raw, o, Backend::Gpu);
    assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
    let (ra, rb) = (a.lens_correction.clone().unwrap(), b.lens_correction.clone().unwrap());
    assert_eq!(
        (ra.distortion, ra.chromatic_aberration, ra.vignetting, ra.area),
        (rb.distortion, rb.chromatic_aberration, rb.vignetting, rb.area),
        "{what}"
    );
    // The GPU's positions are rounded differently at the very edge of the source.
    assert!(ra.invalid_pixels.abs_diff(rb.invalid_pixels) <= 8, "{what}: {} {}", ra.invalid_pixels, rb.invalid_pixels);
    let (far, worst, samples) = if let Some(x) = a.as_f32() {
        let y = b.as_f32().unwrap();
        let d = x.iter().zip(y).map(|(a, b)| (a - b).abs());
        (d.clone().filter(|d| *d > 2e-4).count(), f64::from(d.fold(0.0, f32::max)), x.len())
    } else if let Some(x) = a.as_u8() {
        let y = b.as_u8().unwrap();
        let d = x.iter().zip(y).map(|(a, b)| a.abs_diff(*b));
        (d.clone().filter(|d| *d > 1).count(), f64::from(d.max().unwrap_or(0)), x.len())
    } else {
        let (x, y) = (a.as_u16().unwrap(), b.as_u16().unwrap());
        let d = x.iter().zip(y).map(|(a, b)| a.abs_diff(*b));
        (d.clone().filter(|d| *d > 64).count(), f64::from(d.max().unwrap_or(0)), x.len())
    };
    assert!(far * 1000 <= samples, "{what}: {far} of {samples} samples differ, worst {worst}");
}

const DISTORTION: [[f64; 4]; 3] = [[0.9, 0.12, -0.02, 0.0]; 3];
const ABERRATION: [[f64; 4]; 3] = [[0.902, 0.12, -0.02, 0.0], [0.9, 0.12, -0.02, 0.0], [0.897, 0.121, -0.02, 0.0]];
const PINCUSHION: [[f64; 4]; 3] = [[1.15, -0.14, 0.0, 0.0]; 3];

#[test]
fn gpu_lens_correction_matches_the_cpu() {
    let Some(_gpu) = available() else { return };
    for (ops, name) in [
        (vec![warp(DISTORTION)], "distortion"),
        (vec![warp(ABERRATION)], "aberration"),
        (vec![warp(PINCUSHION)], "pincushion"),
    ] {
        let bytes = file(&ops, 1);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        for resampling in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
            for crop in [LensCrop::PreserveCanvas, LensCrop::AutoCrop, LensCrop::ExpandCanvas] {
                let o = DecodeOptions {
                    demosaic: Demosaic::Bilinear,
                    lens_correction: Some(LensCorrectionOptions { resampling, crop, ..Default::default() }),
                    ..DecodeOptions::new(OutputFormat::LinearRgbF32)
                };
                compare(&raw, &o, &format!("{name} {resampling:?} {crop:?}"));
            }
        }
    }
}

#[test]
fn gpu_lens_correction_matches_the_cpu_on_every_output_and_demosaic() {
    let Some(_gpu) = available() else { return };
    // A DNG's vignetting opcode belongs to the opcode lists, which the GPU does not run: the
    // warp alone here, gains in the next test.
    for orientation in [1u16, 6, 8, 3] {
        let bytes = file(&[warp(ABERRATION)], orientation);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        for output in [OutputFormat::Rgba8, OutputFormat::Rgb16, OutputFormat::LinearRgb16, OutputFormat::LinearRgbF32]
        {
            let demosaics: &[Demosaic] = if orientation == 1 {
                &[Demosaic::Ahd, Demosaic::EdgeAware, Demosaic::HalfSize]
            } else {
                &[Demosaic::Ahd]
            };
            for &demosaic in demosaics {
                let o =
                    DecodeOptions { demosaic, lens_correction: Some(Default::default()), ..DecodeOptions::new(output) };
                compare(&raw, &o, &format!("{orientation} {output:?} {demosaic:?}"));
            }
        }
        let o = DecodeOptions {
            highlights: Highlights::Neutral,
            exposure: 1.5,
            lens_correction: Some(Default::default()),
            ..DecodeOptions::new(OutputFormat::Rgb16)
        };
        compare(&raw, &o, &format!("{orientation} neutral"));
    }
}

/// Gains (a correction without a warp too) and a GPU-resident result.
#[test]
fn gpu_lens_gains_and_resident_output() {
    let Some(_gpu) = available() else { return };
    for ops in [vec![vignette(0.4)], vec![vignette(0.4), warp(DISTORTION)]] {
        let bytes = file(&ops, 1);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        // The opcodes are applied by the lens options only (`apply_opcodes` runs the lists on
        // the CPU).
        let o = DecodeOptions {
            demosaic: Demosaic::Bilinear,
            apply_opcodes: false,
            lens_correction: Some(Default::default()),
            ..DecodeOptions::new(OutputFormat::LinearRgbF32)
        };
        compare(&raw, &o, &format!("{} opcodes", ops.len()));
        let host = decode(&raw, &DecodeOptions { output: OutputFormat::Rgba8, ..o.clone() }, Backend::Gpu);
        let resident = raw
            .decode(DecodeOptions {
                output: OutputFormat::GpuRgba8,
                backend: Backend::Gpu,
                allow_software_gpu: true,
                ..o
            })
            .unwrap();
        assert!(resident.lens_correction.is_some());
        assert_eq!(resident.download().unwrap().as_u8(), host.as_u8());
    }
}

/// An application's own linear image on the GPU, against `correct_image`.
#[test]
fn gpu_corrects_an_applications_image() {
    let Some(_gpu) = available() else { return };
    let bytes = file(&[warp(ABERRATION), vignette(0.3)], 1);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let developed = raw
        .decode(DecodeOptions {
            demosaic: Demosaic::Bilinear,
            apply_opcodes: false,
            ..DecodeOptions::new(OutputFormat::LinearRgbF32)
        })
        .unwrap();
    let options = LensCorrectionOptions::default();
    let want = flashraw::lens::correct_image(&raw, developed.as_f32().unwrap(), W, H, &options).unwrap();
    let input = raw
        .decode(DecodeOptions {
            demosaic: Demosaic::Bilinear,
            apply_opcodes: false,
            backend: Backend::Gpu,
            allow_software_gpu: true,
            ..DecodeOptions::new(OutputFormat::GpuLinearRgbF32)
        })
        .unwrap();
    let (image, report) =
        flashraw_gpu::block_on(flashraw::gpu::lens_correct_linear(&raw, input.as_gpu().unwrap(), &options)).unwrap();
    assert!(report.distortion && report.chromatic_aberration && report.vignetting);
    assert_eq!((image.width(), image.height()), (want.width, want.height));
    let (pixels, _) = image.download().unwrap();
    let flashraw_gpu::HostPixels::F32(got) = pixels else { panic!("f32") };
    let worst = got.iter().zip(&want.rgb).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 2e-3, "{worst}");
}

/// Tiled submissions, and outputs beyond one binding, give the same image.
#[test]
fn gpu_lens_tiles_do_not_change_the_image() {
    let Some(_gpu) = available() else { return };
    let ctx = flashraw::gpu::context().unwrap();
    // 8 bytes per pixel as Rgb16: with bindings capped at 256 KB the output is tiles, and the
    // camera image (12 bytes per pixel) is bound a range of rows at a time.
    for orientation in [1u16, 6] {
        let bytes = file(&[warp(PINCUSHION)], orientation);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        let o = DecodeOptions { lens_correction: Some(Default::default()), ..DecodeOptions::new(OutputFormat::Rgb16) };
        let whole = decode(&raw, &o, Backend::Gpu);
        ctx.set_submission_target_ms(1);
        ctx.override_limits(Some(256 << 10), None);
        let tiled = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o });
        ctx.override_limits(None, None);
        ctx.set_submission_target_ms(flashraw_gpu::DEFAULT_SUBMISSION_TARGET_MS);
        assert!(tiled.unwrap().data == whole.data, "orientation {orientation}");
    }
}

/// What a file requires runs on the GPU too (a warp, and gains around it), or the decode says
/// that it cannot: a pixel opcode has no kernel, so a GPU-resident result fails.
#[test]
fn gpu_required_opcodes() {
    let Some(_gpu) = available() else { return };
    let required = |ops: &[(u32, Vec<u8>)]| dng_with(W, H, 2, &[0, 1, 1, 2], 3.0, &[list_with_flags(ops, 0)]);
    let resident = DecodeOptions {
        output: OutputFormat::GpuRgba8,
        backend: Backend::Gpu,
        allow_software_gpu: true,
        ..DecodeOptions::new(OutputFormat::GpuRgba8)
    };
    for ops in [vec![warp(DISTORTION)], vec![vignette(0.4)], vec![vignette(0.4), warp(DISTORTION)]] {
        let bytes = required(&ops);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        let o = DecodeOptions { demosaic: Demosaic::Bilinear, ..DecodeOptions::new(OutputFormat::Rgba8) };
        let host = decode(&raw, &o, Backend::Cpu);
        let gpu = raw.decode(DecodeOptions { demosaic: Demosaic::Bilinear, ..resident.clone() }).unwrap();
        assert!(gpu.opcodes.iter().all(|s| s.state == flashraw::OpcodeState::Applied), "{:?}", gpu.opcodes);
        let got = gpu.download().unwrap();
        let (a, b) = (host.as_u8().unwrap(), got.as_u8().unwrap());
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 1).count() * 1000 <= a.len(), "{} ops", ops.len());
    }
    // ScalePerRow over the whole image: no GPU kernel.
    let mut body: Vec<u8> = [0, 0, H, W, 0, 3, 1, 1].iter().flat_map(|v: &u32| v.to_be_bytes()).collect();
    body.extend(H.to_be_bytes());
    body.extend((0..H).flat_map(|_| 0.5f32.to_bits().to_be_bytes()));
    let bytes = required(&[(12, body)]);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let e = raw.decode(resident.clone()).unwrap_err();
    assert!(matches!(&e, flashraw::Error::NotAvailable(m) if m.contains("ScalePerRow")), "{e}");
    // The caller's own pipeline: everything pending.
    let f = raw.decode(DecodeOptions { apply_opcodes: false, ..resident }).unwrap();
    assert!(f.opcodes.iter().all(|s| s.state == flashraw::OpcodeState::Pending), "{:?}", f.opcodes);
    // A host result moves to the CPU instead.
    let o = DecodeOptions::new(OutputFormat::Rgba8);
    let a = raw.decode(DecodeOptions { backend: Backend::Cpu, ..o.clone() }).unwrap();
    assert!(raw.decode(o).unwrap().data == a.data);
}

#[test]
fn a_forced_gpu_that_runs_on_the_cpu_says_why() {
    let Some(_gpu) = available() else { return };
    let bytes = file(&[], 1);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let forced = |highlights| DecodeOptions {
        backend: Backend::Gpu,
        allow_software_gpu: true,
        highlights,
        ..DecodeOptions::new(OutputFormat::Rgba8)
    };
    // Blend is developed on the CPU only: the frame is a CPU frame and gives the reason.
    let f = raw.decode(forced(Highlights::Blend)).unwrap();
    let stats = &f.stats.backend;
    assert!(stats.gpu_adapter.is_none(), "ran on the GPU");
    assert!(stats.decode.starts_with("CPU"), "backend {}", stats.decode);
    let why = stats.gpu_fallback.as_deref().expect("no reason recorded");
    assert!(why.contains("blend highlight mode"), "{why}");
    // A setting the GPU does: it runs there, with nothing to explain.
    let f = raw.decode(forced(Highlights::Clip)).unwrap();
    assert!(f.stats.backend.gpu_adapter.is_some() && f.stats.backend.gpu_fallback.is_none());
    // Auto choosing the CPU is not a fallback.
    let auto = DecodeOptions { backend: Backend::Auto, allow_software_gpu: false, ..forced(Highlights::Blend) };
    assert!(raw.decode(auto).unwrap().stats.backend.gpu_fallback.is_none());
}
