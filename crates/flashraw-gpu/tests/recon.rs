//! `Highlights::Reconstruct` on the GPU against the CPU, on synthetic DNGs with clipped
//! areas. Runs on any adapter, software ones included; skipped without one.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

#[path = "../../flashraw/tests/common/synthetic.rs"]
mod synthetic;

use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, Highlights, OutputFormat, RawFrame, Rect};
use synthetic::dng_with;

const W: u32 = 320;
const H: u32 = 240;

/// A mosaic whose bright half runs into the white level, channel by channel.
fn clipped(pattern: &[u8], dim: u16) -> Vec<u8> {
    let neutral: Vec<u8> = [47u32, 100, 100, 100, 53, 100].iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut bytes = dng_with(W, H, dim, pattern, 3.0, &[(0xC628, 5, 3, neutral)]);
    let start = bytes.len() - (W * H * 2) as usize;
    for (i, sample) in bytes[start..].chunks_exact_mut(2).enumerate() {
        let (x, y) = (i as u32 % W, i as u32 / W);
        // Brighter towards the middle: one, two and all three channels clip.
        let d = (x as f32 - W as f32 / 2.0).hypot(y as f32 - H as f32 / 2.0) / (H as f32 / 2.0);
        let gain = 1.2 + 2.4 * (1.0 - d).max(0.0);
        let v = (f32::from(u16::from_le_bytes([sample[0], sample[1]])) * gain).min(65535.0) as u16;
        sample.copy_from_slice(&v.to_le_bytes());
    }
    bytes
}

fn available() -> bool {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu recon", "no GPU adapter");
        return false;
    }
    true
}

fn decode(raw: &FlashRaw<'_>, o: &DecodeOptions, backend: Backend) -> RawFrame {
    let o = DecodeOptions { backend, allow_software_gpu: backend == Backend::Gpu, ..o.clone() };
    let f = raw.decode(o).unwrap();
    assert_eq!(f.stats.backend.gpu_adapter.is_some(), backend == Backend::Gpu, "backend");
    f
}

/// Samples further apart than rounding, and the largest difference.
fn far(a: &RawFrame, b: &RawFrame) -> (usize, f64, usize) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    if let Some(x) = a.as_f32() {
        let d = x.iter().zip(b.as_f32().unwrap()).map(|(a, b)| (a - b).abs());
        (d.clone().filter(|d| *d > 2e-3).count(), f64::from(d.fold(0.0, f32::max)), x.len())
    } else if let Some(x) = a.as_u8() {
        let d = x.iter().zip(b.as_u8().unwrap()).map(|(a, b)| a.abs_diff(*b));
        (d.clone().filter(|d| *d > 1).count(), f64::from(d.max().unwrap_or(0)), x.len())
    } else {
        let d = a.as_u16().unwrap().iter().zip(b.as_u16().unwrap()).map(|(a, b)| a.abs_diff(*b));
        let n = a.as_u16().unwrap().len();
        (d.clone().filter(|d| *d > 200).count(), f64::from(d.max().unwrap_or(0)), n)
    }
}

#[test]
fn gpu_reconstruction_matches_the_cpu() {
    if !available() {
        return;
    }
    let bayer = (2u16, vec![0u8, 1, 1, 2]);
    // X-Trans.
    let xtrans = (
        6u16,
        vec![
            1, 1, 0, 1, 1, 2, 1, 1, 2, 1, 1, 0, 2, 0, 1, 0, 2, 1, 1, 1, 2, 1, 1, 0, 1, 1, 0, 1, 1, 2, 0, 2, 1, 2, 0, 1,
        ],
    );
    for (dim, pattern) in [bayer, xtrans] {
        let bytes = clipped(&pattern, dim);
        let raw = FlashRaw::open(bytes.as_slice()).unwrap();
        let demosaics: &[Demosaic] = if dim == 2 {
            &[Demosaic::Bilinear, Demosaic::HalfSize, Demosaic::Ahd, Demosaic::EdgeAware]
        } else {
            &[Demosaic::Bilinear, Demosaic::EdgeAware]
        };
        for &demosaic in demosaics {
            for output in [OutputFormat::Rgba8, OutputFormat::Rgb16, OutputFormat::LinearRgbF32] {
                for region in [None, Some(Rect::new(37, 22, 200, 150))] {
                    let o = DecodeOptions {
                        demosaic,
                        region,
                        highlights: Highlights::Reconstruct,
                        ..DecodeOptions::new(output)
                    };
                    let (a, b) = (decode(&raw, &o, Backend::Cpu), decode(&raw, &o, Backend::Gpu));
                    let what = format!("{dim} {demosaic:?} {output:?} {region:?}");
                    let (n, worst, samples) = far(&a, &b);
                    assert!(n * 1000 <= samples, "{what}: {n} of {samples} differ, worst {worst}");
                    // The scene does clip: reconstruction is not the plain develop.
                    let plain = DecodeOptions { highlights: Highlights::Clip, ..o.clone() };
                    assert!(decode(&raw, &plain, Backend::Cpu).data != a.data, "{what}: nothing rebuilt");
                }
            }
        }
        // A result that stays on the GPU, which reconstruction could not before.
        let o = DecodeOptions {
            highlights: Highlights::Reconstruct,
            backend: Backend::Gpu,
            allow_software_gpu: true,
            ..DecodeOptions::new(OutputFormat::GpuRgba8)
        };
        let host = decode(&raw, &DecodeOptions { output: OutputFormat::Rgba8, ..o.clone() }, Backend::Gpu);
        let resident = raw.decode(o).unwrap();
        assert_eq!(resident.download().unwrap().as_u8(), host.as_u8(), "{dim}");
    }
}

/// A frame where nothing clips still takes the reconstruction's rendering (no clipping of
/// balanced values), as on the CPU.
#[test]
fn gpu_reconstruction_without_clipping() {
    if !available() {
        return;
    }
    let bytes = synthetic::dng(W, H, 2, &[0, 1, 1, 2], 3.0);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let o = DecodeOptions {
        highlights: Highlights::Reconstruct,
        exposure: 1.0,
        ..DecodeOptions::new(OutputFormat::LinearRgbF32)
    };
    let (n, worst, samples) = far(&decode(&raw, &o, Backend::Cpu), &decode(&raw, &o, Backend::Gpu));
    assert!(n * 1000 <= samples, "{n} of {samples} differ, worst {worst}");
}
