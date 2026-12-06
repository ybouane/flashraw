//! Where the time of a GPU develop goes: device creation, pipeline compilation, upload, each
//! kernel, the rest of the wall time (submission and synchronisation) and the read-back.
//!
//! ```sh
//! cargo run --release -p flashraw-gpu --example gpu_profile -- [WIDTHxHEIGHT ...]
//! ```
//!
//! A synthetic 12-bit mosaic, RGGB for the bilinear and AHD demosaics and the edge-aware one,
//! and X-Trans for the edge-aware one. Times are the median of `FLASHRAW_BENCH_ITERS` (5) runs
//! after one warm-up run that compiles the pipelines.

use flashraw_core::{CfaColor, CfaPattern, FrameInfo, Rect, WhiteLevel};
use flashraw_gpu::{AdapterClass, DevelopOutput, DevelopSpec, EdgeSpec, GpuContext, GpuFrame, GpuOp};
use std::sync::Arc;
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}

fn mosaic(w: u32, h: u32) -> Vec<u16> {
    // Smooth gradients with edges and a little noise: all of one colour would let the
    // demosaics take shortcuts a photograph does not.
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let edge = if (x / 97 + y / 89) % 2 == 0 { 900 } else { 0 };
            let noise = (i.wrapping_mul(2_654_435_761) >> 24) / 4;
            (200 + (x * 7 / 5 + y) % 2400 + edge + noise) as u16
        })
        .collect()
}

fn xtrans() -> CfaPattern {
    let colors: Vec<CfaColor> =
        "GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG".chars().filter_map(CfaColor::from_letter).collect();
    CfaPattern::new(6, 6, &colors).expect("6x6 pattern")
}

fn main() {
    let sizes: Vec<(u32, u32)> = std::env::args()
        .skip(1)
        .filter_map(|a| a.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
        .collect();
    let sizes = if sizes.is_empty() { vec![(2144, 1560), (6000, 4000)] } else { sizes };
    let iters: usize = std::env::var("FLASHRAW_BENCH_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);

    let t = Instant::now();
    let ctx = match flashraw_gpu::block_on(GpuContext::new()) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            println!("no GPU: {e}");
            return;
        }
    };
    println!("adapter: {}  |  device creation {:.1} ms", ctx.info(), t.elapsed().as_secs_f64() * 1e3);
    if ctx.info().class == AdapterClass::Software {
        println!("(a software adapter: these times say nothing about graphics cards)");
    }
    // Measure the kernels as they run in one submission, not as the loss handling splits them.
    ctx.set_submission_target_ms(3_600_000);
    ctx.set_stall_timeout_ms(3_600_000);
    ctx.set_kernel_profiling(true);

    for (w, h) in sizes {
        let data = mosaic(w, h);
        let frame = GpuFrame::from_u16(&data, w, h, 1);
        for (name, cfa, demosaic) in [
            ("bilinear", CfaPattern::RGGB, 0),
            ("ahd", CfaPattern::RGGB, 1),
            ("edge-aware (Bayer)", CfaPattern::RGGB, 2),
            ("edge-aware (X-Trans)", xtrans(), 2),
        ] {
            let mut info = FrameInfo::new(w, h, 12);
            info.cfa = Some(cfa);
            info.white_level = WhiteLevel::uniform(4095);
            let mut fetch = |y: usize, row: &mut [f32]| {
                for (x, v) in row.iter_mut().enumerate() {
                    *v = data[y * w as usize + x] as f32 / 4095.0;
                }
            };
            let edge: Option<EdgeSpec> = match demosaic {
                1 => flashraw::gpu::ahd_spec(&info, (0, 0)),
                2 => {
                    flashraw::gpu::edge_spec(&info, (0, 0), (w as usize, h as usize), [2.0, 1.0, 1.5, 1.0], &mut fetch)
                }
                _ => None,
            };
            assert_eq!(edge.is_some(), demosaic != 0, "{name}: no kernel description");
            let op = GpuOp::Develop(DevelopSpec {
                crop: Rect::full(w, h),
                neutral_highlights: false,
                half_size: false,
                wb: [2.0, 1.0, 1.5, 1.0],
                cam_to_rgb: [[1.6, -0.4, -0.2], [-0.2, 1.4, -0.2], [0.0, -0.5, 1.5]],
                curve: None,
                tone: None,
                orientation: Default::default(),
                output: DevelopOutput::Rgba8,
                levels: None,
                edge,
                recon: None,
            });
            let compiled = ctx.compile_ms();
            let t = Instant::now();
            let first = ctx.run_blocking(&frame, &info, &op).expect("run");
            let first_ms = t.elapsed().as_secs_f64() * 1e3;
            let compile_ms = ctx.compile_ms() - compiled;
            drop(first);

            let (mut up, mut wall, mut down, mut kernel) = (vec![], vec![], vec![], vec![]);
            let mut per: Vec<(&str, Vec<f64>)> = vec![];
            let mut bands = 1;
            // A very slow adapter gets one measured run.
            let n = if first_ms > 5_000.0 { 1 } else { iters };
            for _ in 0..n {
                let t = Instant::now();
                let r = ctx.run_blocking(&frame, &info, &op).expect("run");
                let ran = t.elapsed().as_secs_f64() * 1e3;
                let (_, dl) = r.image.download().expect("download");
                up.push(r.timings.upload_ms);
                wall.push(ran);
                down.push(dl);
                kernel.push(r.kernels.iter().map(|k| k.1).sum());
                bands = r.timings.bands;
                for (i, (kn, ms)) in r.kernels.iter().enumerate() {
                    if per.len() <= i {
                        per.push((kn, vec![]));
                    }
                    per[i].1.push(*ms);
                }
            }
            let (up, wall, down, kernel) = (median(up), median(wall), median(down), median(kernel));
            println!(
                "\n{name} {w}x{h} ({:.1} MP), {bands} band(s): first run {first_ms:.1} ms (pipelines {compile_ms:.1} ms)",
                w as f64 * h as f64 / 1e6
            );
            println!(
                "  upload {up:.1} ms | run wall {wall:.1} ms | kernels {kernel:.1} ms | submit/sync/other {:.1} ms | read-back {down:.1} ms",
                (wall - kernel - up).max(0.0)
            );
            let passes: Vec<String> = per.into_iter().map(|(kn, v)| format!("{kn} {:.2}", median(v))).collect();
            if !passes.is_empty() {
                println!("  per kernel (ms): {}", passes.join(", "));
            }
        }
    }
}
