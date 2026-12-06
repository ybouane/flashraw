//! Kernel-vs-scalar equivalence tests.
//!
//! * Integer kernels (unpack, linearisation LUT) must be bit-exact with
//!   `flashraw_codecs::packed::unpack_row_scalar` (the format decoders' reference).
//! * Float kernels (normalise, develop) are compared with `flashraw::process` with a
//!   documented tolerance: |Δ| <= 1e-5 for normalised samples, |Δ| <= 1e-4 for linear
//!   RGB (GPU division/FMA may differ by a few ULP), and at most ±1 code value on
//!   < 0.1 % of RGBA8 samples (sRGB quantisation boundaries).
//!
//! GPU tests print "skipped" and pass when no adapter is available.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

use flashraw::process::{self, DevelopParams};
use flashraw_codecs::packed::unpack_row_scalar;
use flashraw_core::*;
use flashraw_gpu::reference::{PackedRaster, packed_sample};
use flashraw_gpu::{DevelopOutput, DevelopSpec, GpuFrame, GpuInput, GpuOp, HostPixels};
use std::sync::{Arc, Mutex, MutexGuard};

/// GPU tests run one at a time: some software adapters (the Direct3D 12 WARP driver on
/// Windows CI runners) crash when several devices record and submit concurrently.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn gpu() -> Option<Arc<flashraw_gpu::GpuContext>> {
    match flashraw_gpu::context() {
        Ok(c) => {
            eprintln!("GPU: {}", c.info());
            Some(c)
        }
        Err(e) => {
            fixtures::skip("gpu equivalence", &format!("no GPU adapter: {e}"));
            None
        }
    }
}

fn pseudo(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

const ORDERS: [PackOrder; 4] = [PackOrder::MsbBytes, PackOrder::LsbBytes, PackOrder::Msb16, PackOrder::Msb32];

/// Expected unpack: each row is `src[y*stride .. min(y*stride + row_bytes, len)]` read
/// by the scalar bit pump (zeros beyond), i.e. the DNG/codec row semantics.
fn expected_unpack(src: &[u8], w: usize, h: usize, bits: u32, order: PackOrder, stride: usize) -> Vec<u16> {
    let row_bytes = (w * bits as usize).div_ceil(8);
    let mut out = vec![0u16; w * h];
    for y in 0..h {
        let s = src.get(y * stride..).unwrap_or(&[]);
        let s = &s[..row_bytes.min(s.len())];
        unpack_row_scalar(s, &mut out[y * w..(y + 1) * w], bits, order);
    }
    out
}

#[test]
fn reference_model_matches_scalar_unpack() {
    // Runs everywhere (no GPU): the scalar mirror of the WGSL addressing is bit-exact
    // with the codec reference for every order, depth, odd widths, padded/unaligned
    // strides and truncated payloads.
    for bits in 1..=16u32 {
        for order in ORDERS {
            for w in [1usize, 3, 8, 13, 64, 101] {
                let h = 5;
                let row_bytes = (w * bits as usize).div_ceil(8);
                for stride in [row_bytes, row_bytes + 3, row_bytes + 8] {
                    for cut in [0usize, 5] {
                        let len = (stride * h).saturating_sub(cut);
                        let src = pseudo(len, bits as u64 * 7919 + w as u64 + stride as u64);
                        let want = expected_unpack(&src, w, h, bits, order, stride);
                        let r = PackedRaster { bits, order, row_stride: stride, row_bytes };
                        let got = flashraw_gpu::reference::unpack(&src, &r, w, h);
                        assert_eq!(got, want, "bits {bits} {order:?} w {w} stride {stride} cut {cut}");
                    }
                }
            }
        }
    }
    let _ = packed_sample;
}

#[test]
fn gpu_unpack_bit_exact() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let info = FrameInfo::new(8, 8, 16);
    let mut cases = 0;
    for bits in 1..=16u32 {
        for order in ORDERS {
            for (w, h) in [(1usize, 3usize), (7, 5), (33, 9), (257, 17)] {
                let row_bytes = (w * bits as usize).div_ceil(8);
                for (stride, cut) in [(row_bytes, 0usize), (row_bytes + 3, 0), (row_bytes + 1, 7)] {
                    let len = (stride * h).saturating_sub(cut);
                    let src = pseudo(len, bits as u64 * 31 + w as u64 * 7 + stride as u64);
                    let want = expected_unpack(&src, w, h, bits, order, stride);
                    let frame = GpuFrame {
                        input: GpuInput::Packed { data: &src, bits, order, row_stride: stride },
                        raster_width: w as u32,
                        raster_height: h as u32,
                        cpp: 1,
                        window: Rect::full(w as u32, h as u32),
                        origin: (0, 0),
                        linearization: None,
                    };
                    let run = ctx.run_blocking(&frame, &info, &GpuOp::Unpack).unwrap();
                    let HostPixels::U16(got) = run.image.download().unwrap().0 else { panic!("format") };
                    assert_eq!(got, want, "bits {bits} {order:?} {w}x{h} stride {stride} cut {cut}");
                    cases += 1;
                }
            }
        }
    }
    eprintln!("{cases} unpack cases bit-exact");
}

#[test]
fn gpu_unpack_window_and_lut() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h, bits) = (301usize, 47usize, 14u32);
    let stride = (w * bits as usize).div_ceil(8) + 5;
    let src = pseudo(stride * h, 99);
    let full = expected_unpack(&src, w, h, bits, PackOrder::MsbBytes, stride);
    let lut: Vec<u16> = (0..12000u32).map(|v| (v * 3 / 2 + 7) as u16).collect();
    let win = Rect::new(13, 9, 200, 31);
    let frame = GpuFrame {
        input: GpuInput::Packed { data: &src, bits, order: PackOrder::MsbBytes, row_stride: stride },
        raster_width: w as u32,
        raster_height: h as u32,
        cpp: 1,
        window: Rect::full(w as u32, h as u32),
        origin: (0, 0),
        linearization: None,
    }
    .with_window(win)
    .with_linearization(Some(&lut));
    let info = FrameInfo::new(w as u32, h as u32, 14);
    let run = ctx.run_blocking(&frame, &info, &GpuOp::Unpack).unwrap();
    let HostPixels::U16(got) = run.image.download().unwrap().0 else { panic!() };
    let last = *lut.last().unwrap();
    for y in 0..win.height as usize {
        for x in 0..win.width as usize {
            let v = full[(y + win.y as usize) * w + x + win.x as usize];
            let want = lut.get(v as usize).copied().unwrap_or(last);
            assert_eq!(got[y * win.width as usize + x], want, "({x},{y})");
        }
    }
    // u16 input through the same kernel (CPU-decoded upload path) with odd width.
    let data: Vec<u16> = (0..(w * h) as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 18) as u16).collect();
    let run = ctx.run_blocking(&GpuFrame::from_u16(&data, w as u32, h as u32, 1), &info, &GpuOp::Unpack).unwrap();
    assert_eq!(run.image.download().unwrap().0, HostPixels::U16(data));
}

/// A frame with non-trivial calibration: 2x2 black pattern, row/col deltas,
/// per-colour white levels.
fn calibrated_info(w: u32, h: u32, cfa: Option<CfaPattern>, cpp: u32) -> FrameInfo {
    let mut info = FrameInfo::new(w, h, 14);
    info.cpp = cpp;
    info.cfa = cfa;
    info.black_level = BlackLevel::pattern2x2([510.0, 512.0, 509.0, 515.0]);
    // Deltas sized for the sensor (origin offsets below stay inside).
    info.black_level.row_deltas = (0..h + 8).map(|y| (y % 5) as f32 * 0.5).collect();
    info.black_level.col_deltas = (0..w + 8).map(|x| (x % 3) as f32 * -0.25).collect();
    info.white_level = WhiteLevel { values: vec![16000, 16383, 15800] };
    info.white_balance = WhiteBalance::from_multipliers(2.1, 1.0, 1.6, 1.0);
    info
}

fn synthetic_u16(w: u32, h: u32, cpp: u32, seed: u32) -> RawImage {
    let mut img = RawImage::new_u16(w, h, cpp, &Limits::default()).unwrap();
    for (i, v) in img.u16_mut().iter_mut().enumerate() {
        // Smooth gradient + noise, spanning below black to above white.
        let x = (i as u32 / cpp) % w;
        let y = (i as u32 / cpp) / w;
        let n = (i as u32).wrapping_mul(2_654_435_761).wrapping_add(seed) >> 22;
        *v = (300 + x * 40 + y * 25 + n).min(16383) as u16;
    }
    img
}

fn max_abs_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[test]
fn gpu_normalize_matches_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    for (cfa, cpp) in [(Some(CfaPattern::RGGB), 1u32), (None, 3), (None, 1)] {
        let (w, h) = (123u32, 77u32);
        let info = calibrated_info(w, h, cfa, cpp);
        let img = synthetic_u16(w, h, cpp, 5);
        let origin = (3, 1);
        let want = process::normalize(&img, &info, origin, false);
        let frame = GpuFrame::from_u16(img.u16(), w, h, cpp).with_origin(origin);
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Normalize).unwrap();
        let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
        let d = max_abs_diff(&got, &want);
        eprintln!("normalize cfa={:?} cpp={cpp}: max |Δ| = {d:e}", cfa.is_some());
        assert!(d <= 1e-5, "max diff {d}");
    }
}

struct DevCase {
    name: &'static str,
    cfa: Option<CfaPattern>,
    cpp: u32,
}

fn xtrans() -> CfaPattern {
    let s = "GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG";
    let colors: Vec<CfaColor> = s.chars().map(|c| CfaColor::from_letter(c).unwrap()).collect();
    CfaPattern::new(6, 6, &colors).unwrap()
}

fn cmp_rgba(got: &[u8], want: &[u8], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let mut off = 0usize;
    for (a, b) in got.iter().zip(want) {
        let d = (*a as i32 - *b as i32).abs();
        assert!(d <= 1, "{what}: diff {d}");
        off += (d > 0) as usize;
    }
    let frac = off as f64 / got.len() as f64;
    eprintln!("{what}: {off} of {} RGBA8 samples differ by 1 ({:.4}%)", got.len(), frac * 100.0);
    assert!(frac < 1e-3, "{what}: too many off-by-one samples ({frac})");
}

#[test]
fn gpu_develop_matches_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let cases = [
        DevCase { name: "bayer", cfa: Some(CfaPattern::RGGB), cpp: 1 },
        DevCase { name: "xtrans", cfa: Some(xtrans()), cpp: 1 },
        DevCase { name: "rgb", cfa: None, cpp: 3 },
        DevCase { name: "mono", cfa: None, cpp: 1 },
    ];
    let (w, h) = (157u32, 93u32);
    let orientations = [
        Orientation::Normal,
        Orientation::FlipH,
        Orientation::Rotate180,
        Orientation::FlipV,
        Orientation::Transpose,
        Orientation::Rotate90,
        Orientation::Transverse,
        Orientation::Rotate270,
    ];
    let cm = ColorMatrices {
        color: vec![
            ColorMatrix::new(Illuminant::D65, 3, vec![0.6, -0.1, -0.05, -0.4, 1.2, 0.2, -0.1, 0.25, 0.6]).unwrap(),
        ],
        ..Default::default()
    };
    for case in &cases {
        let mut info = calibrated_info(w, h, case.cfa, case.cpp);
        info.color_matrices = cm.clone();
        let img = synthetic_u16(w, h, case.cpp, 11);
        let origin = (1, 3);
        for half in [false, true] {
            if half && case.name == "mono" {
                // The CPU reference yields black for half-size mono (it averages a channel
                // it never accumulates); the GPU produces the grey average. Not compared.
                continue;
            }
            for (oi, &orientation) in orientations.iter().enumerate() {
                let crop = Rect::new(5, 4, w - 9, h - 7);
                let mut params = DevelopParams::new(
                    &info,
                    if half { flashraw::Demosaic::HalfSize } else { flashraw::Demosaic::Bilinear },
                    crop,
                );
                params.orientation = orientation;
                let dev = process::develop(&img, &info, origin, &params, false).unwrap();
                let spec = |output| DevelopSpec {
                    crop,
                    neutral_highlights: false,
                    half_size: half,
                    wb: params.wb,
                    cam_to_rgb: params.cam_to_rgb,
                    curve: None,
                    tone: None,
                    orientation,
                    output,
                    levels: None,
                    edge: None,
                    recon: None,
                };
                let frame = GpuFrame::from_u16(img.u16(), w, h, case.cpp).with_origin(origin);
                let what = format!("{} half={half} orient={orientation:?}", case.name);
                if oi == 0 {
                    let run =
                        ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec(DevelopOutput::LinearRgbF32))).unwrap();
                    assert_eq!((run.image.width(), run.image.height()), (dev.width, dev.height));
                    let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
                    let d = max_abs_diff(&got, &dev.rgb);
                    eprintln!("{what}: linear max |Δ| = {d:e}");
                    assert!(d <= 1e-4, "{what}: linear diff {d}");
                }
                let (ow, oh, want) = process::develop_rgba8(&img, &info, origin, &params, false).unwrap();
                let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec(DevelopOutput::Rgba8))).unwrap();
                assert_eq!((run.image.width(), run.image.height()), (ow, oh), "{what}");
                let HostPixels::U8(got) = run.image.download().unwrap().0 else { panic!() };
                cmp_rgba(&got, &want, &what);
            }
        }
    }
}

#[test]
fn gpu_develop_from_packed_and_f32() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h, bits) = (211u32, 64u32, 12u32);
    let stride = (w * bits).div_ceil(8) as usize + 2; // padded, unaligned rows
    let src = pseudo(stride * h as usize, 3);
    for order in ORDERS {
        let unpacked = expected_unpack(&src, w as usize, h as usize, bits, order, stride);
        let mut img = RawImage::new_u16(w, h, 1, &Limits::default()).unwrap();
        img.u16_mut().copy_from_slice(&unpacked);
        let mut info = calibrated_info(w, h, Some(CfaPattern::RGGB), 1);
        info.white_level = WhiteLevel::uniform(4095);
        info.black_level = BlackLevel::uniform(64.0);
        let crop = Rect::new(2, 2, w - 4, h - 4);
        let params = DevelopParams::new(&info, flashraw::Demosaic::Bilinear, crop);
        let dev = process::develop(&img, &info, (0, 0), &params, false).unwrap();
        let frame = GpuFrame {
            input: GpuInput::Packed { data: &src, bits, order, row_stride: stride },
            raster_width: w,
            raster_height: h,
            cpp: 1,
            window: Rect::full(w, h),
            origin: (0, 0),
            linearization: None,
        };
        let spec = DevelopSpec {
            crop,
            neutral_highlights: false,
            half_size: false,
            wb: params.wb,
            cam_to_rgb: params.cam_to_rgb,
            curve: None,
            tone: None,
            orientation: Orientation::Normal,
            output: DevelopOutput::LinearRgbF32,
            levels: None,
            edge: None,
            recon: None,
        };
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec)).unwrap();
        let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
        let d = max_abs_diff(&got, &dev.rgb);
        eprintln!("packed {order:?}: linear max |Δ| = {d:e}");
        assert!(d <= 1e-4);
    }
    // Float input (floating-point DNG path).
    let mut img = RawImage::new_f32(64, 48, 1, &Limits::default()).unwrap();
    for (i, v) in img.f32_mut().iter_mut().enumerate() {
        *v = (i % 977) as f32 / 977.0;
    }
    let mut info = FrameInfo::new(64, 48, 16);
    info.sample_format = SampleFormat::F32;
    info.cfa = Some(CfaPattern::RGGB);
    info.white_level = WhiteLevel::uniform(1);
    let params = DevelopParams::new(&info, flashraw::Demosaic::Bilinear, Rect::full(64, 48));
    let dev = process::develop(&img, &info, (0, 0), &params, false).unwrap();
    let PixelData::F32(data) = &img.data else { panic!() };
    let spec = DevelopSpec {
        crop: Rect::full(64, 48),
        neutral_highlights: false,
        half_size: false,
        wb: params.wb,
        cam_to_rgb: params.cam_to_rgb,
        curve: None,
        tone: None,
        orientation: Orientation::Normal,
        output: DevelopOutput::LinearRgbF32,
        levels: None,
        edge: None,
        recon: None,
    };
    let run = ctx.run_blocking(&GpuFrame::from_f32(data, 64, 48, 1), &info, &GpuOp::Develop(spec)).unwrap();
    let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
    assert!(max_abs_diff(&got, &dev.rgb) <= 1e-4);
}

#[test]
fn gpu_image_to_texture() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let info = {
        let mut i = FrameInfo::new(40, 30, 12);
        i.cfa = Some(CfaPattern::RGGB);
        i
    };
    let img = synthetic_u16(40, 30, 1, 1);
    let spec = DevelopSpec {
        crop: Rect::full(40, 30),
        neutral_highlights: false,
        half_size: false,
        wb: [1.0; 4],
        cam_to_rgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        curve: None,
        tone: None,
        orientation: Orientation::Rotate90,
        output: DevelopOutput::Rgba8,
        levels: None,
        edge: None,
        recon: None,
    };
    let run = ctx.run_blocking(&GpuFrame::from_u16(img.u16(), 40, 30, 1), &info, &GpuOp::Develop(spec)).unwrap();
    let tex = run.image.to_texture().unwrap();
    assert_eq!((tex.width(), tex.height()), (30, 40));
    // Read the texture back and compare with the buffer.
    let dev = ctx.device();
    let bpr = 256u32; // >= 30 * 4, aligned
    let rb = dev.create_buffer(&flashraw_gpu::wgpu::BufferDescriptor {
        label: None,
        size: (bpr * 40) as u64,
        usage: flashraw_gpu::wgpu::BufferUsages::MAP_READ | flashraw_gpu::wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = dev.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        flashraw_gpu::wgpu::TexelCopyBufferInfo {
            buffer: &rb,
            layout: flashraw_gpu::wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: None,
            },
        },
        tex.size(),
    );
    ctx.queue().submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    rb.map_async(flashraw_gpu::wgpu::MapMode::Read, .., move |r| tx.send(r).unwrap());
    dev.poll(flashraw_gpu::wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let view = rb.get_mapped_range(..).unwrap();
    let HostPixels::U8(px) = run.image.download().unwrap().0 else { panic!() };
    for y in 0..40usize {
        assert_eq!(&view[y * bpr as usize..y * bpr as usize + 120], &px[y * 120..(y + 1) * 120]);
    }
}

// ---- Tiling ---------------------------------------------------------------------
//
// A second context with tiny limit overrides forces every frame through many bands
// (row bands bound as sub-ranges of one output buffer, or one buffer per band). The
// banded result must be bit-identical to the untiled run, and match the CPU.

/// (label, max binding, max buffer): sub-range output bands, and tiled outputs.
const TILE_LIMITS: [(&str, u64, Option<u64>); 2] = [("subrange", 4096, None), ("tiled", 4096, Some(4096))];

fn tiny_context() -> Option<Arc<flashraw_gpu::GpuContext>> {
    gpu()?;
    match flashraw_gpu::block_on(flashraw_gpu::GpuContext::new()) {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            fixtures::skip("gpu equivalence", &format!("no GPU adapter: {e}"));
            None
        }
    }
}

fn download(run: &flashraw_gpu::GpuRun) -> HostPixels {
    run.image.download().unwrap().0
}

#[test]
fn gpu_tiled_develop_matches_untiled_and_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let Some(tiny) = tiny_context() else { return };
    let cases = [
        DevCase { name: "bayer", cfa: Some(CfaPattern::RGGB), cpp: 1 },
        DevCase { name: "xtrans", cfa: Some(xtrans()), cpp: 1 },
        DevCase { name: "rgb", cfa: None, cpp: 3 },
        DevCase { name: "mono", cfa: None, cpp: 1 },
    ];
    let (w, h) = (157u32, 93u32);
    let orientations = [
        Orientation::Normal,
        Orientation::FlipH,
        Orientation::Rotate180,
        Orientation::FlipV,
        Orientation::Transpose,
        Orientation::Rotate90,
        Orientation::Transverse,
        Orientation::Rotate270,
    ];
    let mut runs = 0;
    for case in &cases {
        let info = calibrated_info(w, h, case.cfa, case.cpp);
        let img = synthetic_u16(w, h, case.cpp, 23);
        let origin = (3, 1);
        for half in [false, true] {
            if half && case.name == "mono" {
                continue; // see gpu_develop_matches_cpu
            }
            // Odd crop origin: the band origin must keep the CFA phase.
            let crop = Rect::new(3, 5, w - 8, h - 9);
            let demosaic = if half { flashraw::Demosaic::HalfSize } else { flashraw::Demosaic::Bilinear };
            for (oi, &orientation) in orientations.iter().enumerate() {
                let mut params = DevelopParams::new(&info, demosaic, crop);
                params.orientation = orientation;
                let frame = GpuFrame::from_u16(img.u16(), w, h, case.cpp).with_origin(origin);
                let mut outputs = vec![DevelopOutput::Rgba8];
                if oi == 0 {
                    outputs.push(DevelopOutput::LinearRgbF32);
                }
                for output in outputs {
                    let op = GpuOp::Develop(DevelopSpec {
                        crop,
                        neutral_highlights: false,
                        half_size: half,
                        wb: params.wb,
                        cam_to_rgb: params.cam_to_rgb,
                        curve: None,
                        tone: None,
                        orientation,
                        output,
                        levels: None,
                        edge: None,
                        recon: None,
                    });
                    let base = ctx.run_blocking(&frame, &info, &op).unwrap();
                    assert_eq!(base.timings.bands, 1);
                    let want = download(&base);
                    for (label, binding, buffer) in TILE_LIMITS {
                        tiny.override_limits(Some(binding), buffer);
                        let run = tiny.run_blocking(&frame, &info, &op).unwrap();
                        let what = format!("{} half={half} {orientation:?} {output:?} {label}", case.name);
                        assert!(run.timings.bands > 4, "{what}: {} bands", run.timings.bands);
                        let rotated = orientation.swaps_dimensions() && output == DevelopOutput::Rgba8;
                        assert_eq!(run.image.is_tiled(), label == "tiled" || rotated, "{what}");
                        assert_eq!((run.image.width(), run.image.height()), (base.image.width(), base.image.height()));
                        let got = download(&run);
                        assert!(got == want, "{what}: banded result differs from untiled");
                        if let HostPixels::U8(got) = got {
                            let (_, _, cpu) = process::develop_rgba8(&img, &info, origin, &params, false).unwrap();
                            cmp_rgba(&got, &cpu, &what);
                        } else if let HostPixels::F32(got) = got {
                            let cpu = process::develop(&img, &info, origin, &params, false).unwrap();
                            assert!(max_abs_diff(&got, &cpu.rgb) <= 1e-4, "{what}");
                        }
                        runs += 1;
                    }
                }
            }
        }
    }
    tiny.override_limits(None, None);
    eprintln!("{runs} banded develop runs identical to untiled");
}

#[test]
fn gpu_tiled_unpack_and_normalize() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let Some(tiny) = tiny_context() else { return };
    // Odd row length (bands must start on whole u16 pairs), padded unaligned stride,
    // truncated payload, window with odd origin, linearisation LUT.
    let (w, h, bits) = (301usize, 97usize, 14u32);
    let stride = (w * bits as usize).div_ceil(8) + 5;
    let lut: Vec<u16> = (0..12000u32).map(|v| (v * 3 / 2 + 7) as u16).collect();
    let mut info = calibrated_info(w as u32, h as u32, Some(CfaPattern::RGGB), 1);
    info.white_level = WhiteLevel::uniform(16383);
    for (oi, order) in ORDERS.into_iter().enumerate() {
        let src = pseudo(stride * h - 9, 7 + oi as u64);
        let full = GpuFrame {
            input: GpuInput::Packed { data: &src, bits, order, row_stride: stride },
            raster_width: w as u32,
            raster_height: h as u32,
            cpp: 1,
            window: Rect::full(w as u32, h as u32),
            origin: (0, 0),
            linearization: None,
        };
        let want = expected_unpack(&src, w, h, bits, order, stride);
        let windowed = full.with_window(Rect::new(13, 9, 201, 81)).with_linearization(Some(&lut));
        for (frame, lut) in [(full, None), (windowed, Some(&lut))] {
            for op in [GpuOp::Unpack, GpuOp::Normalize] {
                let base = download(&ctx.run_blocking(&frame, &info, &op).unwrap());
                if let (GpuOp::Unpack, HostPixels::U16(got)) = (&op, &base) {
                    let win = frame.window;
                    for y in 0..win.height as usize {
                        for x in 0..win.width as usize {
                            let v = want[(y + win.y as usize) * w + x + win.x as usize];
                            let v = lut.map(|l| l.get(v as usize).copied().unwrap_or(*l.last().unwrap())).unwrap_or(v);
                            assert_eq!(got[y * win.width as usize + x], v);
                        }
                    }
                }
                for (label, binding, buffer) in TILE_LIMITS {
                    tiny.override_limits(Some(binding), buffer);
                    let run = tiny.run_blocking(&frame, &info, &op).unwrap();
                    assert!(run.timings.bands > 4, "{op:?} {label}: {} bands", run.timings.bands);
                    assert_eq!(run.image.is_tiled(), label == "tiled");
                    assert!(download(&run) == base, "{order:?} {op:?} {label}: banded differs");
                }
            }
        }
    }
    tiny.override_limits(None, None);
}

#[test]
fn gpu_tiled_packed_develop_and_texture() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let Some(tiny) = tiny_context() else { return };
    let (w, h, bits) = (211u32, 130u32, 12u32);
    let stride = (w * bits).div_ceil(8) as usize + 2;
    let src = pseudo(stride * h as usize, 5);
    let mut info = calibrated_info(w, h, Some(CfaPattern::RGGB), 1);
    info.white_level = WhiteLevel::uniform(4095);
    info.black_level = BlackLevel::uniform(64.0);
    for order in ORDERS {
        let frame = GpuFrame {
            input: GpuInput::Packed { data: &src, bits, order, row_stride: stride },
            raster_width: w,
            raster_height: h,
            cpp: 1,
            window: Rect::full(w, h),
            origin: (0, 0),
            linearization: None,
        }
        .with_window(Rect::new(1, 3, w - 2, h - 5));
        for orientation in [Orientation::Normal, Orientation::Rotate90] {
            let op = GpuOp::Develop(DevelopSpec {
                crop: Rect::new(1, 1, w - 6, h - 9),
                neutral_highlights: false,
                half_size: false,
                wb: [2.0, 1.0, 1.5, 1.0],
                cam_to_rgb: [[1.6, -0.4, -0.2], [-0.2, 1.4, -0.2], [0.0, -0.5, 1.5]],
                curve: None,
                tone: None,
                orientation,
                output: DevelopOutput::Rgba8,
                levels: None,
                edge: None,
                recon: None,
            });
            let base = ctx.run_blocking(&frame, &info, &op).unwrap();
            let want = download(&base);
            for (label, binding, buffer) in TILE_LIMITS {
                tiny.override_limits(Some(binding), buffer);
                let run = tiny.run_blocking(&frame, &info, &op).unwrap();
                assert!(run.timings.bands > 4);
                assert!(download(&run) == want, "{order:?} {orientation:?} {label}");
                // The texture assembled from the bands equals the untiled texture.
                let a = read_texture(&tiny, &run.image.to_texture().unwrap());
                let b = read_texture(&ctx, &base.image.to_texture().unwrap());
                assert!(a == b, "{order:?} {orientation:?} {label}: texture");
                if run.image.is_tiled() {
                    let t = run.image.tiles();
                    let area: u64 = t.iter().map(|t| t.rect.width as u64 * t.rect.height as u64).sum();
                    assert_eq!(area, run.image.width() as u64 * run.image.height() as u64);
                    assert!(run.image.buffer().is_none());
                }
            }
        }
    }
    tiny.override_limits(None, None);
}

/// Texture contents as tightly packed RGBA8 rows.
fn read_texture(ctx: &flashraw_gpu::GpuContext, tex: &flashraw_gpu::wgpu::Texture) -> Vec<u8> {
    use flashraw_gpu::wgpu;
    let (tw, th) = (tex.width(), tex.height());
    let bpr = (tw * 4).div_ceil(256) * 256;
    let dev = ctx.device();
    let rb = dev.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (bpr * th) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = dev.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &rb,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: None },
        },
        tex.size(),
    );
    ctx.queue().submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    rb.map_async(wgpu::MapMode::Read, .., move |r| tx.send(r).unwrap());
    dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let view = rb.get_mapped_range(..).unwrap();
    let mut out = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th as usize {
        out.extend_from_slice(&view[y * bpr as usize..y * bpr as usize + tw as usize * 4]);
    }
    out
}

/// Runs everywhere: the GPU's 16-bit sRGB table is the CPU's.
#[test]
fn srgb16_table_matches_cpu() {
    assert_eq!(flashraw_gpu::srgb16_table(), process::srgb16_lut());
}

/// 16-bit samples within one step (one code, or one half-float ULP when `half`) on < 1 % of
/// the samples: 16 bits resolve the few-ULP f32 differences (FMA, division) that the f32
/// output's 1e-4 tolerance absorbs (measured on Metal: <= 0.21 %; software Vulkan: 0).
fn cmp_u16(got: &[u16], want: &[u16], half: bool, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    // Half floats are ordered like their sign-magnitude bit patterns.
    let key = |h: u16| if half && h & 0x8000 != 0 { -((h & 0x7fff) as i32) } else { h as i32 };
    let mut off = 0usize;
    for (a, b) in got.iter().zip(want) {
        let d = (key(*a) - key(*b)).abs();
        assert!(d <= 1, "{what}: diff {d} ({a:#06x} vs {b:#06x})");
        off += (d > 0) as usize;
    }
    let frac = off as f64 / got.len() as f64;
    eprintln!("{what}: {off} of {} samples differ by one step ({:.4}%)", got.len(), frac * 100.0);
    assert!(frac < 1e-2, "{what}: too many off-by-one samples ({frac})");
}

#[test]
fn gpu_develop_16bit_outputs_match_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h) = (157u32, 93u32);
    let cm = ColorMatrices {
        color: vec![
            ColorMatrix::new(Illuminant::D65, 3, vec![0.6, -0.1, -0.05, -0.4, 1.2, 0.2, -0.1, 0.25, 0.6]).unwrap(),
        ],
        ..Default::default()
    };
    let levels = [None, process::Levels::new(1.5, 0.05, 0.8).unwrap()];
    for (name, cfa, cpp) in [("bayer", Some(CfaPattern::RGGB), 1), ("xtrans", Some(xtrans()), 1), ("rgb", None, 3)] {
        let mut info = calibrated_info(w, h, cfa, cpp);
        info.color_matrices = cm.clone();
        let img = synthetic_u16(w, h, cpp, 5);
        let origin = (1, 3);
        let frame = GpuFrame::from_u16(img.u16(), w, h, cpp).with_origin(origin);
        for half in [false, true] {
            for orientation in
                [Orientation::Normal, Orientation::Rotate90, Orientation::Rotate180, Orientation::Transverse]
            {
                for lv in levels {
                    let crop = Rect::new(5, 4, w - 9, h - 7);
                    let demosaic = if half { flashraw::Demosaic::HalfSize } else { flashraw::Demosaic::Bilinear };
                    let mut params = DevelopParams::new(&info, demosaic, crop);
                    params.orientation = orientation;
                    params.levels = lv;
                    for (output, enc) in [
                        (DevelopOutput::Rgb16, process::RgbEncoding::Srgb16),
                        (DevelopOutput::LinearRgb16, process::RgbEncoding::Linear16),
                        (DevelopOutput::LinearRgbF16, process::RgbEncoding::LinearF16),
                    ] {
                        let what = format!("{name} half={half} {orientation:?} {output:?} levels={lv:?}");
                        let (ow, oh, ch, want) =
                            process::develop_encoded(&img, &info, origin, &params, enc, false).unwrap();
                        let spec = DevelopSpec {
                            crop,
                            neutral_highlights: false,
                            half_size: half,
                            wb: params.wb,
                            cam_to_rgb: params.cam_to_rgb,
                            curve: None,
                            tone: None,
                            orientation,
                            output,
                            levels: lv.map(|l| [l.scale, l.offset]),
                            edge: None,
                            recon: None,
                        };
                        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec)).unwrap();
                        assert_eq!(
                            (run.image.width(), run.image.height(), run.image.channels()),
                            (ow, oh, 4),
                            "{what}"
                        );
                        assert_eq!(ch, 3);
                        let HostPixels::U16(got) = run.image.download_rgb().unwrap().0 else { panic!() };
                        let want = match &want {
                            flashraw::RawPixelData::F16(v) | flashraw::RawPixelData::U16(v) => v,
                            _ => panic!("{what}"),
                        };
                        cmp_u16(&got, want, enc == process::RgbEncoding::LinearF16, &what);
                        // The full 4-sample download carries alpha (65535 or half 1.0).
                        let HostPixels::U16(all) = run.image.download().unwrap().0 else { panic!() };
                        let alpha = if enc == process::RgbEncoding::LinearF16 { 0x3c00 } else { 0xffff };
                        assert!(all.chunks_exact(4).all(|p| p[3] == alpha), "{what}");
                    }
                }
            }
        }
    }
}

/// Output colour spaces: the folded matrix and the curve tables give the GPU the same
/// results as the CPU (RGBA8 within the usual ±1, 16-bit within one code, linear within 1e-4).
#[test]
fn gpu_color_spaces_match_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h) = (157u32, 93u32);
    let cm = ColorMatrices {
        color: vec![
            ColorMatrix::new(Illuminant::D65, 3, vec![0.6, -0.1, -0.05, -0.4, 1.2, 0.2, -0.1, 0.25, 0.6]).unwrap(),
        ],
        ..Default::default()
    };
    let mut info = calibrated_info(w, h, Some(CfaPattern::RGGB), 1);
    info.color_matrices = cm;
    let img = synthetic_u16(w, h, 1, 9);
    let origin = (1, 3);
    let frame = GpuFrame::from_u16(img.u16(), w, h, 1).with_origin(origin);
    let crop = Rect::new(5, 4, w - 9, h - 7);
    for cs in flashraw::ColorSpace::ALL {
        let params = DevelopParams::new(&info, flashraw::Demosaic::Bilinear, crop).with_color_space(cs);
        let curve = match &params.curve {
            flashraw::OutputCurve::Shared(t) => Some(flashraw_gpu::GpuCurve { lut8: &t.lut8, lut16: &t.lut16 }),
            _ => None,
        };
        let spec = |output| DevelopSpec {
            crop,
            neutral_highlights: false,
            half_size: false,
            wb: params.wb,
            cam_to_rgb: params.cam_to_rgb,
            curve,
            tone: None,
            orientation: params.orientation,
            output,
            levels: None,
            edge: None,
            recon: None,
        };
        let what = format!("{cs:?}");
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec(DevelopOutput::LinearRgbF32))).unwrap();
        let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
        let dev = process::develop(&img, &info, origin, &params, false).unwrap();
        assert!(max_abs_diff(&got, &dev.rgb) <= 1e-4, "{what}: linear");
        let (_, _, want) = process::develop_rgba8(&img, &info, origin, &params, false).unwrap();
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec(DevelopOutput::Rgba8))).unwrap();
        let HostPixels::U8(got) = run.image.download().unwrap().0 else { panic!() };
        cmp_rgba(&got, &want, &format!("{what} rgba8"));
        let (_, _, _, want) =
            process::develop_encoded(&img, &info, origin, &params, process::RgbEncoding::Srgb16, false).unwrap();
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec(DevelopOutput::Rgb16))).unwrap();
        let HostPixels::U16(got) = run.image.download_rgb().unwrap().0 else { panic!() };
        let flashraw::RawPixelData::U16(want) = want else { panic!() };
        cmp_u16(&got, &want, false, &format!("{what} rgb16"));
        // The standard tone (with a DNG baseline exposure): the same table and arithmetic on both
        // sides. The curve is steep in the shadows, so float rounding there can move a code more.
        let tone = std::sync::Arc::new(process::ToneMap::new(0.3, &cs.matrix_from_srgb()));
        let toned = DevelopParams { tone: Some(tone.clone()), ..params.clone() };
        let spec_t = |output| DevelopSpec { tone: Some(tone.gpu()), ..spec(output) };
        let (_, _, want) = process::develop_rgba8(&img, &info, origin, &toned, false).unwrap();
        let (_, _, plain) = process::develop_rgba8(&img, &info, origin, &params, false).unwrap();
        assert_ne!(want, plain, "{what}: the tone changed nothing");
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec_t(DevelopOutput::Rgba8))).unwrap();
        let HostPixels::U8(got) = run.image.download().unwrap().0 else { panic!() };
        let off: Vec<u8> = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).collect();
        let over = off.iter().filter(|&&d| d > 1).count();
        assert!(
            off.iter().all(|&d| d <= 3) && over * 1000 <= off.len(),
            "{what} toned rgba8: {over} samples off by more than 1"
        );
        let (_, _, _, want) =
            process::develop_encoded(&img, &info, origin, &toned, process::RgbEncoding::Srgb16, false).unwrap();
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec_t(DevelopOutput::Rgb16))).unwrap();
        let HostPixels::U16(got) = run.image.download_rgb().unwrap().0 else { panic!() };
        let flashraw::RawPixelData::U16(want) = want else { panic!() };
        let worst = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 64, "{what} toned rgb16: {worst} codes");
        // The linear outputs ignore it.
        let run = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec_t(DevelopOutput::LinearRgbF32))).unwrap();
        let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
        assert!(max_abs_diff(&got, &dev.rgb) <= 1e-4, "{what}: toned linear");
    }
}

/// A noisy Bayer scene with edges and flat patches: a gradient, a bright disc, a dark bar and
/// coloured patches, with pseudo-random noise of about 2 % of white.
fn noisy_scene(w: u32, h: u32, seed: u64) -> RawImage {
    let mut img = RawImage::new_u16(w, h, 1, &Limits::default()).unwrap();
    let mut s = seed | 1;
    let mut noise = || {
        // Sum of four uniforms: roughly normal.
        let mut t = 0.0f32;
        for _ in 0..4 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            t += (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
        }
        t
    };
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut v = 0.15 + 0.4 * fx;
            if (fx - 0.6).powi(2) + (fy - 0.4).powi(2) < 0.04 {
                v = 0.75;
            }
            if (0.2..0.3).contains(&fx) {
                v = 0.05;
            }
            // Colour patches: one channel of the mosaic brighter.
            let c = (x % 2) + 2 * (y % 2);
            if fy > 0.7 && ((fx * 5.0) as u32 & 1 == 0) && c == 0 {
                v *= 1.6;
            }
            let n = 0.02 * noise() * 2.0 * (0.3 + v).sqrt();
            let raw = 512.0 + (v + n).clamp(0.0, 1.0) * (16000.0 - 512.0);
            img.u16_mut()[(y * w + x) as usize] = raw as u16;
        }
    }
    img
}

/// The develop of `noisy_scene` on the CPU and on `ctx` (linear RGB).
fn noisy_develop(
    ctx: &Arc<flashraw_gpu::GpuContext>,
    w: u32,
    h: u32,
) -> (process::Developed, flashraw_gpu::GpuRun, FrameInfo, DevelopParams) {
    let mut info = FrameInfo::new(w, h, 14);
    info.cfa = Some(CfaPattern::RGGB);
    info.black_level = BlackLevel::uniform(512.0);
    info.white_level = WhiteLevel { values: vec![16000] };
    info.white_balance = WhiteBalance::from_multipliers(1.9, 1.0, 1.5, 1.0);
    let img = noisy_scene(w, h, 7);
    let params = DevelopParams::new(&info, flashraw::Demosaic::Bilinear, Rect::full(w, h));
    let frame = GpuFrame::from_u16(img.u16(), w, h, 1);
    let spec = DevelopSpec {
        crop: Rect::full(w, h),
        neutral_highlights: false,
        half_size: false,
        wb: params.wb,
        cam_to_rgb: params.cam_to_rgb,
        curve: None,
        tone: None,
        orientation: Orientation::Normal,
        output: DevelopOutput::LinearRgbF32,
        levels: None,
        edge: None,
        recon: None,
    };
    let lin = ctx.run_blocking(&frame, &info, &GpuOp::Develop(spec)).unwrap();
    let dev = process::develop(&img, &info, (0, 0), &params, false).unwrap();
    (dev, lin, info, params)
}

/// Mean, 99.9th percentile and largest of `|a - b|`.
fn diff_stats(a: &[f32], b: &[f32]) -> (f64, f32, f32) {
    assert_eq!(a.len(), b.len());
    let mut d: Vec<f32> = a.iter().zip(b).map(|(x, y)| (x - y).abs()).collect();
    let mean = d.iter().map(|&v| v as f64).sum::<f64>() / d.len() as f64;
    d.sort_by(f32::total_cmp);
    (mean, d[d.len() * 999 / 1000], d[d.len() - 1])
}

/// The noise reduction on the GPU against the CPU (`flashraw::denoise`), on linear RGB and on a
/// display output. Not bit-identical: a coefficient that sits on the hard threshold can flip
/// with the rounding of the DCT (the GPU may fuse multiply-adds), which moves the samples of
/// the blocks around it, and the sums run in another order. Thresholds: on linear RGB a mean
/// difference of at most 2e-6 and a 99.9th percentile of at most 1e-4 (measured: 2e-7 and 6e-6 on
/// Metal and Vulkan; the noise reduction moves samples by about 1e-2); on RGBA8 every sample within
/// 3 codes and at most 0.1 % more than 1 code off (measured: none).
#[test]
fn gpu_noise_reduction_matches_cpu() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h) = (347u32, 229u32);
    let (dev, lin, _, _) = noisy_develop(&ctx, w, h);
    let HostPixels::F32(gl) = lin.image.download().unwrap().0 else { panic!() };
    assert!(max_abs_diff(&gl, &dev.rgb) <= 1e-4);
    for (luma, chroma) in [(0.5f32, 0.0f32), (0.0, 0.5), (0.2, 0.0), (1.0, 1.0), (0.5, 0.3)] {
        let mut want = process::Developed { width: dev.width, height: dev.height, rgb: dev.rgb.clone() };
        flashraw::denoise::apply(&mut want, luma, chroma, false).unwrap();
        let s = flashraw::denoise::gpu_spec(w, h, luma, chroma, DevelopOutput::LinearRgbF32);
        let run = ctx.denoise_blocking(&lin.image, &s).unwrap();
        let HostPixels::F32(got) = run.image.download().unwrap().0 else { panic!() };
        let (mean, p999, max) = diff_stats(&got, &want.rgb);
        let (change, _, _) = diff_stats(&want.rgb, &dev.rgb);
        eprintln!(
            "luma {luma} chroma {chroma}: mean |Δ| {mean:.2e}, 99.9 % {p999:.2e}, max {max:.2e} \
             (the noise reduction moves samples by {change:.2e})"
        );
        assert!(mean <= 2e-6 && p999 <= 1e-4, "luma {luma} chroma {chroma}: mean {mean}, 99.9 % {p999}");
    }
    // A display output: the standard tone, rotated.
    let (luma, chroma) = (0.5, 0.5);
    let mut want = process::Developed { width: dev.width, height: dev.height, rgb: dev.rgb.clone() };
    flashraw::denoise::apply(&mut want, luma, chroma, false).unwrap();
    let tone = process::ToneMap::new(0.0, &[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    tone.apply_image(&mut want, false);
    let (ow, oh, want8) = process::to_rgba8(&want, Orientation::Rotate90, false);
    let s = flashraw_gpu::DenoiseSpec {
        orientation: Orientation::Rotate90,
        tone: Some(tone.gpu()),
        ..flashraw::denoise::gpu_spec(w, h, luma, chroma, DevelopOutput::Rgba8)
    };
    let run = ctx.denoise_blocking(&lin.image, &s).unwrap();
    assert_eq!((run.image.width(), run.image.height()), (ow, oh));
    let HostPixels::U8(got) = run.image.download().unwrap().0 else { panic!() };
    let over = got.iter().zip(&want8).filter(|(a, b)| a.abs_diff(**b) > 1).count();
    let worst = got.iter().zip(&want8).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    eprintln!("rgba8: {over} of {} samples more than 1 code off, at most {worst}", got.len());
    assert!(worst <= 3 && over * 1000 <= got.len(), "rgba8: {over} samples off by more than 1, at most {worst}");
}

/// Frames beyond one storage binding: the planes in row chunks with halos, the DCT passes in
/// bands of block rows, tiled input and output. The result is the same bit for bit as in one
/// chunk (the same operations in the same order).
#[test]
fn gpu_noise_reduction_in_chunks_matches_one_chunk() {
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let Some(tiny) = tiny_context() else { return };
    let (w, h) = (203u32, 700u32);
    let (_, lin, _, _) = noisy_develop(&ctx, w, h);
    let outputs = [(DevelopOutput::LinearRgbF32, Orientation::Normal), (DevelopOutput::Rgba8, Orientation::Rotate270)];
    let mut whole = Vec::new();
    for &(output, orientation) in &outputs {
        let s = flashraw_gpu::DenoiseSpec { orientation, ..flashraw::denoise::gpu_spec(w, h, 0.6, 0.7, output) };
        whole.push(ctx.denoise_blocking(&lin.image, &s).unwrap().image.download().unwrap().0);
    }
    // 400 KB: two chunks of the planes; 150 KB: six chunks, halos spanning several chunks on
    // the coarse levels, and bands of a few block rows.
    for binding in [400u64 << 10, 150 << 10] {
        tiny.override_limits(Some(binding), None);
        let (_, lin_t, _, _) = noisy_develop(&tiny, w, h);
        assert!(lin_t.image.byte_len() as u64 > binding);
        for (&(output, orientation), want) in outputs.iter().zip(&whole) {
            let s = flashraw_gpu::DenoiseSpec { orientation, ..flashraw::denoise::gpu_spec(w, h, 0.6, 0.7, output) };
            let run = tiny.denoise_blocking(&lin_t.image, &s).unwrap();
            assert!(run.timings.bands > 1, "{binding}: one chunk");
            assert_eq!(&run.image.download().unwrap().0, want, "{binding} {output:?}");
        }
    }
    tiny.override_limits(None, None);
}

/// A buffer the caller made, filled with `data`.
fn caller_buffer(ctx: &flashraw_gpu::GpuContext, data: &[f32], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let bytes: &[u8] = bytemuck::cast_slice(data);
    let b = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("caller"),
        size: bytes.len() as u64,
        usage,
        mapped_at_creation: true,
    });
    b.slice(..).get_mapped_range_mut().unwrap().copy_from_slice(bytes);
    b.unmap();
    b
}

/// The noise reduction of an image in the caller's buffers (one, or full-width row bands) is the
/// same as of FlashRaw's own, and noise models passed back give the same result as measuring
/// again, at any strengths; models that do not cover a strength are measured again.
#[test]
fn caller_buffers_and_cached_noise_models() {
    use flashraw_gpu::{GpuImage, GpuPixelFormat, GpuTile, NoiseModels};
    let _serial = serial();
    let Some(ctx) = gpu() else { return };
    let (w, h) = (203u32, 151u32);
    let (_, lin, _, _) = noisy_develop(&ctx, w, h);
    let HostPixels::F32(px) = lin.image.download().unwrap().0 else { panic!() };
    let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
    let spec = |luma, chroma| flashraw::denoise::gpu_spec(w, h, luma, chroma, DevelopOutput::LinearRgbF32);
    let run = |img: &GpuImage, luma, chroma, noise: Option<Arc<NoiseModels>>| {
        let (r, m) = flashraw_gpu::block_on(ctx.denoise_cached(img, &spec(luma, chroma), noise)).unwrap();
        (r.image.download().unwrap().0, m)
    };
    let own = ctx.denoise_blocking(&lin.image, &spec(0.6, 0.7)).unwrap().image.download().unwrap().0;

    // One buffer.
    let one = GpuImage::from_buffer(&ctx, caller_buffer(&ctx, &px, usage), w, h, 3, GpuPixelFormat::F32).unwrap();
    let (got, models) = run(&one, 0.6, 0.7, None);
    assert_eq!(got, own);
    assert_eq!((models.width, models.height), (w, h));
    assert!(models.planes.iter().all(|p| p.len() > 1), "{:?}", models.planes.each_ref().map(|p| p.len()));
    // Cached models: the same result at these and at other strengths, and the same models back.
    for (luma, chroma) in [(0.6, 0.7), (0.2, 1.0), (1.0, 0.1)] {
        let (fresh, _) = run(&one, luma, chroma, None);
        let (cached, back) = run(&one, luma, chroma, Some(models.clone()));
        assert_eq!(cached, fresh, "luma {luma} chroma {chroma}");
        assert!(Arc::ptr_eq(&back, &models));
    }
    // Models without the luma levels are measured again when the luma is denoised.
    let (_, chroma_only) = run(&one, 0.0, 0.5, None);
    assert_eq!(chroma_only.planes[0].len(), 1);
    let (got, again) = run(&one, 0.6, 0.7, Some(chroma_only.clone()));
    assert!(!Arc::ptr_eq(&again, &chroma_only));
    assert_eq!(got, own);
    // Another size: measured again.
    let other = Arc::new(NoiseModels { width: w + 1, ..(*models).clone() });
    assert!(!Arc::ptr_eq(&run(&one, 0.6, 0.7, Some(other.clone())).1, &other));
    // The convenience of the flashraw crate.
    let (img, _) = flashraw::gpu::denoise_linear_blocking(&one, 0.6, 0.7, Some(models.clone())).unwrap();
    assert_eq!(img.download().unwrap().0, own);
    // The buffer stays the caller's.
    assert!(one.into_buffer().is_ok());

    // Row bands.
    let row = w as usize * 3;
    let cut = 64u32;
    let tiles = vec![
        GpuTile { rect: Rect::new(0, 0, w, cut), buffer: caller_buffer(&ctx, &px[..cut as usize * row], usage) },
        GpuTile { rect: Rect::new(0, cut, w, h - cut), buffer: caller_buffer(&ctx, &px[cut as usize * row..], usage) },
    ];
    let banded = GpuImage::from_tiles(&ctx, tiles, w, h, 3, GpuPixelFormat::F32).unwrap();
    assert!(banded.is_tiled());
    assert_eq!(run(&banded, 0.6, 0.7, None).0, own);

    // What is refused.
    let small = caller_buffer(&ctx, &px[..row], usage);
    assert!(GpuImage::from_buffer(&ctx, small, w, h, 3, GpuPixelFormat::F32).is_err());
    let no_storage = caller_buffer(&ctx, &px, wgpu::BufferUsages::COPY_SRC);
    assert!(GpuImage::from_buffer(&ctx, no_storage, w, h, 3, GpuPixelFormat::F32).is_err());
    let gap = vec![
        GpuTile { rect: Rect::new(0, 0, w, cut), buffer: caller_buffer(&ctx, &px[..cut as usize * row], usage) },
        GpuTile { rect: Rect::new(0, cut + 1, w, h - cut - 1), buffer: caller_buffer(&ctx, &px[..], usage) },
    ];
    assert!(GpuImage::from_tiles(&ctx, gap, w, h, 3, GpuPixelFormat::F32).is_err());
    let narrow = vec![GpuTile { rect: Rect::new(0, 0, w - 1, h), buffer: caller_buffer(&ctx, &px, usage) }];
    assert!(GpuImage::from_tiles(&ctx, narrow, w, h, 3, GpuPixelFormat::F32).is_err());
}
