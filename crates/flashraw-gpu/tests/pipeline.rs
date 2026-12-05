//! End-to-end: `FlashRaw::decode` with `Backend::Gpu` vs `Backend::Cpu` on real files.
//!
//! Files: every file in `$FLASHRAW_GPU_SAMPLES`, or every `*.dng` in
//! `<workspace>/samples` by default. Skipped when there is no GPU adapter or no samples.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, OutputFormat, RawPixelData, Rect, Stage};
use std::path::PathBuf;

fn samples() -> Vec<PathBuf> {
    let env = std::env::var_os("FLASHRAW_GPU_SAMPLES").map(PathBuf::from);
    let all = env.is_some();
    let dir = env.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples"));
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| {
            d.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && (all || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn ready() -> Option<Vec<PathBuf>> {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return None;
    }
    let s = samples();
    if s.is_empty() {
        fixtures::skip("gpu pipeline", "FLASHRAW_GPU_SAMPLES not set");
        return None;
    }
    Some(s)
}

fn opts(backend: Backend, output: OutputFormat) -> DecodeOptions {
    // The tests also run where the only adapter is a software one (CI machines without a GPU).
    let allow_software_gpu = backend == Backend::Gpu || output.is_gpu_resident();
    DecodeOptions { backend, output, allow_software_gpu, ..DecodeOptions::new(output) }
}

fn rgba_close(a: &[u8], b: &[u8], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}");
    let mut off = 0usize;
    for (x, y) in a.iter().zip(b) {
        let d = (*x as i32 - *y as i32).abs();
        assert!(d <= 1, "{what}: |Δ| = {d}");
        off += (d != 0) as usize;
    }
    let frac = off as f64 / a.len() as f64;
    eprintln!("  {what}: {off} samples off by one ({:.5}%)", frac * 100.0);
    assert!(frac < 1e-3, "{what}");
}

#[test]
fn gpu_backend_matches_cpu_on_files() {
    let Some(files) = ready() else { return };
    for path in files {
        let raw = FlashRaw::open_path(&path).unwrap();
        let caps = raw.capabilities();
        eprintln!(
            "{} ({}x{}, gpu_unpack={})",
            path.display(),
            raw.frame_info().width,
            raw.frame_info().height,
            caps.gpu_unpack
        );

        // Raw u16 straight from the packed payload: bit-exact with the CPU decoder.
        if caps.gpu_unpack {
            let cpu = raw.decode(opts(Backend::Cpu, OutputFormat::RawU16)).unwrap();
            let gpu = raw.decode(opts(Backend::Gpu, OutputFormat::RawU16)).unwrap();
            // Frames whose black level is measured from masked pixels are decoded on the CPU.
            if !raw.frame_info().black_from_masked {
                assert!(gpu.stats.backend.decode.starts_with("GPU"), "{}", gpu.stats.backend.decode);
            }
            assert_eq!(cpu.as_u16().unwrap(), gpu.as_u16().unwrap(), "raw u16");
            let reg = Rect::new(333, 211, 1001, 517);
            let cpu = raw.decode_region(reg, opts(Backend::Cpu, OutputFormat::RawU16)).unwrap();
            let gpu = raw.decode_region(reg, opts(Backend::Gpu, OutputFormat::RawU16)).unwrap();
            assert_eq!(cpu.as_u16().unwrap(), gpu.as_u16().unwrap(), "raw u16 region");
        }

        // Full RGBA8 develop.
        for demosaic in [Demosaic::Bilinear, Demosaic::HalfSize] {
            let o = DecodeOptions { demosaic, ..opts(Backend::Cpu, OutputFormat::Rgba8) };
            let cpu = raw.decode(o.clone()).unwrap();
            let gpu = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o }).unwrap();
            assert_eq!((cpu.width, cpu.height), (gpu.width, gpu.height));
            assert!(gpu.stats.stage_ms(Stage::GpuCompute) > 0.0);
            eprintln!("  stats: {:?} | {:?}", gpu.stats.backend.postprocess, gpu.stats.stages);
            rgba_close(cpu.as_u8().unwrap(), gpu.as_u8().unwrap(), &format!("rgba8 {demosaic:?}"));
        }

        // 16-bit and half-float RGB (computed as 4-sample pixels, downloaded as 3), with levels.
        for output in [OutputFormat::Rgb16, OutputFormat::LinearRgb16, OutputFormat::LinearRgbF16] {
            let o = DecodeOptions { exposure: 0.5, black_point: 0.01, ..opts(Backend::Cpu, output) };
            let cpu = raw.decode(o.clone()).unwrap();
            let gpu = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o }).unwrap();
            assert_eq!((cpu.width, cpu.height, cpu.cpp, cpu.orientation), (gpu.width, gpu.height, 3, gpu.orientation));
            let (a, b, half) = match (&cpu.data, &gpu.data) {
                (RawPixelData::U16(a), RawPixelData::U16(b)) => (a, b, false),
                (RawPixelData::F16(a), RawPixelData::F16(b)) => (a, b, true),
                _ => panic!("{output}: sample types differ"),
            };
            // Half floats compare in ULPs, ordered by their sign-magnitude bits (-0 == +0).
            let key = |h: u16| if half && h & 0x8000 != 0 { -((h & 0x7fff) as i32) } else { h as i32 };
            let off = a.iter().zip(b).filter(|(x, y)| key(**x) != key(**y)).count();
            let worst = a.iter().zip(b).map(|(x, y)| (key(*x) - key(*y)).abs()).max().unwrap_or(0);
            eprintln!("  {output}: {off} samples differ (max {worst} steps)");
            assert!(worst <= 1 && (off as f64) < a.len() as f64 * 1e-3, "{output}");
        }

        // Region decodes with an odd origin: linear RGB and normalised samples.
        let reg = Rect::new(1001, 503, 1200, 800);
        let cpu = raw.decode_region(reg, opts(Backend::Cpu, OutputFormat::LinearRgbF32)).unwrap();
        let gpu = raw.decode_region(reg, opts(Backend::Gpu, OutputFormat::LinearRgbF32)).unwrap();
        let d = cpu.as_f32().unwrap().iter().zip(gpu.as_f32().unwrap()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        eprintln!("  linear region max |Δ| = {d:e}");
        assert!(d <= 1e-4);
        let cpu = raw.decode_region(reg, opts(Backend::Cpu, OutputFormat::NormalizedF32)).unwrap();
        let gpu = raw.decode_region(reg, opts(Backend::Gpu, OutputFormat::NormalizedF32)).unwrap();
        let d = cpu.as_f32().unwrap().iter().zip(gpu.as_f32().unwrap()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(d <= 1e-5, "normalized {d}");

        // GPU-resident output, then download: identical to the downloaded variant.
        let resident = raw.decode(opts(Backend::Auto, OutputFormat::GpuRgba8)).unwrap();
        let g = resident.as_gpu().expect("gpu data").clone();
        assert_eq!(g.len(), resident.data.len());
        assert_eq!(resident.stats.stage_ms(Stage::GpuDownload), 0.0);
        let host = resident.download().unwrap();
        assert_eq!(host.output, OutputFormat::Rgba8);
        let direct = raw.decode(opts(Backend::Gpu, OutputFormat::Rgba8)).unwrap();
        assert_eq!(host.as_u8(), direct.as_u8());
        assert!(matches!(host.data, RawPixelData::U8(_)));

        if let Some(d) = flashraw::gpu::auto_decision(&raw, &opts(Backend::Auto, OutputFormat::Rgba8)) {
            eprintln!("  auto (rgba8): gpu={} ({})", d.use_gpu, d.reason);
        }

        // Forced tiling (16 MB bindings): row bands into one output buffer, then one
        // buffer per band. Bit-identical to the untiled GPU result.
        if direct.data.byte_len() <= 32 << 20 {
            continue;
        }
        let ctx = flashraw::gpu::context().unwrap();
        let half =
            raw.decode(DecodeOptions { demosaic: Demosaic::HalfSize, ..opts(Backend::Gpu, OutputFormat::Rgba8) });
        let half = half.unwrap();
        let unpacked = caps.gpu_unpack.then(|| raw.decode(opts(Backend::Gpu, OutputFormat::RawU16)).unwrap());
        let direct16 = raw.decode(opts(Backend::Gpu, OutputFormat::Rgb16)).unwrap();
        for (label, buffer) in [("subrange", None), ("tiled", Some(16u64 << 20))] {
            ctx.override_limits(Some(16 << 20), buffer);
            let t = raw.decode(opts(Backend::Gpu, OutputFormat::Rgba8)).unwrap();
            let post = t.stats.backend.postprocess.clone().unwrap_or_default();
            eprintln!("  {label}: {post}");
            assert!(post.contains("bands"), "{post}");
            assert!(t.as_u8() == direct.as_u8(), "{label}: tiled rgba8 differs");
            let t16 = raw.decode(opts(Backend::Gpu, OutputFormat::Rgb16)).unwrap();
            assert!(t16.as_u16() == direct16.as_u16(), "{label}: tiled rgb16 differs");
            let r = raw.decode(opts(Backend::Gpu, OutputFormat::GpuRgba8)).unwrap();
            let g = r.as_gpu().unwrap();
            assert_eq!(g.is_tiled(), buffer.is_some() || raw.frame_info().orientation.swaps_dimensions());
            assert!(r.download().unwrap().as_u8() == direct.as_u8(), "{label}: tiled resident differs");
            let o = DecodeOptions { demosaic: Demosaic::HalfSize, ..opts(Backend::Gpu, OutputFormat::Rgba8) };
            assert!(raw.decode(o).unwrap().as_u8() == half.as_u8(), "{label}: tiled half-size differs");
            if let Some(u) = &unpacked {
                let t = raw.decode(opts(Backend::Gpu, OutputFormat::RawU16)).unwrap();
                assert!(t.as_u16() == u.as_u16(), "{label}: tiled unpack differs");
            }
        }
        ctx.override_limits(None, None);
    }
}

#[test]
fn resident_outputs_require_gpu_backend() {
    let Some(files) = ready() else { return };
    let raw = FlashRaw::open_path(&files[0]).unwrap();
    assert!(raw.decode(opts(Backend::Cpu, OutputFormat::GpuRgba8)).is_err());
    // Default decode (Auto + RawU16) stays on the CPU.
    let f = raw.decode(DecodeOptions::new(OutputFormat::RawU16)).unwrap();
    assert!(f.stats.backend.gpu_adapter.is_none());
}

/// Colour spaces end to end on the bundled fixture (needs a GPU adapter, not the samples):
/// the GPU backend matches the CPU in every built-in space, GPU-resident outputs honour the
/// space, and an output ICC profile falls back to the CPU (resident outputs refuse it).
#[test]
fn gpu_color_spaces_and_profile_fallback() {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return;
    }
    use flashraw::{ColorSpace, OutputProfile};
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../npm/tests/fixtures/canon-5d3-mlv.dng");
    let raw = FlashRaw::open_path(path).unwrap();
    for cs in ColorSpace::ALL {
        let o =
            DecodeOptions { color_space: cs, demosaic: Demosaic::HalfSize, ..opts(Backend::Cpu, OutputFormat::Rgba8) };
        let cpu = raw.decode(o.clone()).unwrap();
        let gpu = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o.clone() }).unwrap();
        assert!(gpu.stats.stage_ms(Stage::GpuCompute) > 0.0, "{cs:?} ran on the GPU");
        assert_eq!((gpu.color_space, gpu.icc_profile()), (cs, Some(&cs.icc_profile()[..])));
        rgba_close(cpu.as_u8().unwrap(), gpu.as_u8().unwrap(), &format!("rgba8 {cs:?}"));
        let res = raw
            .decode(DecodeOptions {
                backend: Backend::Gpu,
                allow_software_gpu: true,
                output: OutputFormat::GpuRgba8,
                ..o
            })
            .unwrap();
        assert_eq!(res.color_space, cs);
        let host = res.download().unwrap();
        rgba_close(cpu.as_u8().unwrap(), host.as_u8().unwrap(), &format!("gpu-rgba8 {cs:?}"));
    }
    let p = OutputProfile::new(ColorSpace::DisplayP3.icc_profile());
    let o = DecodeOptions {
        output_profile: Some(p),
        demosaic: Demosaic::HalfSize,
        ..opts(Backend::Gpu, OutputFormat::Rgba8)
    };
    let f = raw.decode(o.clone()).unwrap();
    assert!(f.stats.backend.gpu_adapter.is_none(), "profile conversion runs on the CPU");
    assert_eq!(f.color_space, ColorSpace::Custom);
    let res = DecodeOptions { output: OutputFormat::GpuRgba8, ..o };
    assert!(matches!(raw.decode(res), Err(flashraw::Error::InvalidArgument(_))));
}

/// Noise reduction end to end on the bundled fixture: the GPU backend runs it (no CPU fallback)
/// and matches the CPU on the display outputs (thresholds of `tests/equivalence.rs`); GPU-resident
/// outputs take it too.
#[test]
fn gpu_noise_reduction_end_to_end() {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return;
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../npm/tests/fixtures/canon-5d3-mlv.dng");
    let raw = FlashRaw::open_path(path).unwrap();
    let nr = |backend, output| DecodeOptions {
        luma_noise_reduction: 0.5,
        chroma_noise_reduction: 0.5,
        ..opts(backend, output)
    };
    let cpu = raw.decode(nr(Backend::Cpu, OutputFormat::Rgba8)).unwrap();
    let gpu = raw.decode(nr(Backend::Gpu, OutputFormat::Rgba8)).unwrap();
    let post = gpu.stats.backend.postprocess.clone().unwrap_or_default();
    assert!(post.starts_with("GPU"), "{post}");
    let (a, b) = (cpu.as_u8().unwrap(), gpu.as_u8().unwrap());
    let over = a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 1).count();
    let worst = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
    eprintln!("  rgba8: {over} of {} samples more than 1 code off, at most {worst}", a.len());
    assert!(worst <= 3 && over * 1000 <= a.len());
    let cpu = raw.decode(nr(Backend::Cpu, OutputFormat::Rgb16)).unwrap();
    let gpu = raw.decode(nr(Backend::Gpu, OutputFormat::Rgb16)).unwrap();
    let (a, b) = (cpu.as_u16().unwrap(), gpu.as_u16().unwrap());
    let mean = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64;
    eprintln!("  rgb16: mean |Δ| {mean:.3} codes");
    assert!(mean <= 1.0, "rgb16: mean {mean}");
    let resident = raw.decode(nr(Backend::Gpu, OutputFormat::GpuRgba8)).unwrap();
    let direct = raw.decode(nr(Backend::Gpu, OutputFormat::Rgba8)).unwrap();
    assert_eq!(resident.download().unwrap().as_u8(), direct.as_u8());
}

/// The standard tone on the GPU takes the same brightness offset as on the CPU for formats other
/// than DNG (the camera database's, `FlashRaw::tone_exposure`). Runs on up to three such files of
/// the corpus (`$FLASHRAW_CORPUS` or `<workspace>/corpus`); skipped without a GPU or the corpus.
#[test]
fn gpu_tone_takes_the_camera_database_offset() {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return;
    }
    let mut fx = fixtures::Fixtures::new("gpu tone offset");
    let mut stack = vec![fx.root().to_path_buf()];
    let mut files = Vec::new();
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                stack.push(p);
            } else if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) {
                files.push(p);
            }
        }
    }
    fx.scanned("non-DNG file with a database offset (GPU tone)", files.len());
    let mut checked = 0;
    for path in files {
        let Ok(raw) = FlashRaw::open_path(&path) else { continue };
        let ev = raw.tone_exposure();
        if ev.abs() < 0.2 || raw.metadata().dng.is_some() {
            continue;
        }
        let o = DecodeOptions { demosaic: Demosaic::HalfSize, ..opts(Backend::Cpu, OutputFormat::Rgb16) };
        let Ok(cpu) = raw.decode(o.clone()) else { continue };
        let gpu = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o }).unwrap();
        let (a, b) = (cpu.as_u16().unwrap(), gpu.as_u16().unwrap());
        assert_eq!(a.len(), b.len());
        let mean = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64;
        eprintln!("  {} (offset {ev:+.2}): mean |Δ| {mean:.2} codes", path.display());
        // Rounding is about a code; an offset of 0.2 stops left out moves the mid-tones by thousands.
        assert!(mean <= 16.0, "{}: mean {mean}", path.display());
        checked += 1;
        if checked == 3 {
            break;
        }
    }
    if checked == 0 {
        fixtures::skip("gpu pipeline", "no corpus file with a database offset");
    }
}

#[path = "../../flashraw/tests/common/synthetic.rs"]
mod synthetic;

/// A DNG with a 3 x 4 gain table map that varies with position and brightness (version 1,
/// weights on R, G, B and max), optionally with a tone curve and an EXIF orientation.
fn gain_map_dng(curve: bool, orientation: u16) -> Vec<u8> {
    let (v, h, n) = (3u32, 4u32, 9u32);
    let mut b = Vec::new();
    b.extend(v.to_le_bytes());
    b.extend(h.to_le_bytes());
    for x in [0.34f64, 0.27, 0.1, 0.05] {
        b.extend(x.to_le_bytes());
    }
    b.extend(n.to_le_bytes());
    for w in [0.2f32, 0.4, 0.1, 0.0, 0.3] {
        b.extend(w.to_le_bytes());
    }
    for i in 0..v * h {
        for k in 0..n {
            let g = 0.4 + ((i * 7) % 11) as f32 * 0.2 + (n - k) as f32 * 0.1;
            b.extend(g.to_le_bytes());
        }
    }
    let mut tags = vec![(0xCD2Du16, 7u16, b.len() as u32, b)];
    tags.push((0x0112, 3, 1, orientation.to_le_bytes().to_vec()));
    if curve {
        let c: Vec<u8> = [0.0f32, 0.0, 0.25, 0.45, 1.0, 1.0].iter().flat_map(|x| x.to_le_bytes()).collect();
        tags.push((0xC6FC, 11, 6, c));
    }
    synthetic::dng_with(600, 400, 2, &[0, 1, 1, 2], 4.0, &tags)
}

/// The gain table map on the GPU: the same pixels as on the CPU (as the noise reduction, it
/// is encoded by a second pass), in every orientation, at half size, in a region, with noise
/// reduction, with the file's tone curve and for GPU-resident outputs.
#[test]
fn gpu_gain_table_map_matches_cpu() {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return;
    }
    let region = Rect { x: 101, y: 51, width: 300, height: 220 };
    for (curve, orientation) in [(false, 1u16), (true, 6), (false, 8), (true, 3)] {
        let bytes = gain_map_dng(curve, orientation);
        let raw = FlashRaw::open(&bytes[..]).unwrap();
        assert!(raw.metadata().dng.as_ref().unwrap().gain_table_map.is_some());
        for (label, o) in [
            ("bilinear", DecodeOptions { demosaic: Demosaic::Bilinear, ..DecodeOptions::new(OutputFormat::RawU16) }),
            ("half", DecodeOptions { demosaic: Demosaic::HalfSize, ..DecodeOptions::new(OutputFormat::RawU16) }),
            (
                "region",
                DecodeOptions {
                    demosaic: Demosaic::Bilinear,
                    region: Some(region),
                    ..DecodeOptions::new(OutputFormat::RawU16)
                },
            ),
            (
                "exposure",
                DecodeOptions {
                    demosaic: Demosaic::Bilinear,
                    exposure: -0.7,
                    ..DecodeOptions::new(OutputFormat::RawU16)
                },
            ),
            (
                "noise",
                DecodeOptions {
                    demosaic: Demosaic::Bilinear,
                    luma_noise_reduction: 0.4,
                    chroma_noise_reduction: 0.6,
                    ..DecodeOptions::new(OutputFormat::RawU16)
                },
            ),
        ] {
            let o = DecodeOptions { output: OutputFormat::Rgb16, ..o };
            let cpu =
                raw.decode(DecodeOptions { backend: Backend::Cpu, allow_software_gpu: false, ..o.clone() }).unwrap();
            let gpu =
                raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o.clone() }).unwrap();
            assert!(gpu.stats.stage_ms(Stage::GpuCompute) > 0.0);
            assert_eq!((cpu.width(), cpu.height()), (gpu.width(), gpu.height()));
            let (a, b) = (cpu.as_u16().unwrap(), gpu.as_u16().unwrap());
            let mean = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64;
            let over = a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 64).count();
            eprintln!("  curve {curve} orientation {orientation} {label}: mean |Δ| {mean:.2}, {over} over 64");
            assert!(mean <= 4.0 && over * 500 <= a.len(), "{label}: mean {mean}, {over} samples far off");
            // The map is not a no-op here.
            let linear = raw
                .decode(DecodeOptions {
                    tone: flashraw::Tone::Linear,
                    backend: Backend::Cpu,
                    allow_software_gpu: false,
                    ..o
                })
                .unwrap();
            assert!(linear.as_u16().unwrap() != a);
        }
        let o = DecodeOptions {
            demosaic: Demosaic::Bilinear,
            backend: Backend::Gpu,
            allow_software_gpu: true,
            ..DecodeOptions::new(OutputFormat::RawU16)
        };
        let host = raw.decode(DecodeOptions { output: OutputFormat::Rgba8, ..o.clone() }).unwrap();
        let resident = raw.decode(DecodeOptions { output: OutputFormat::GpuRgba8, ..o.clone() }).unwrap();
        assert_eq!(resident.download().unwrap().as_u8(), host.as_u8());
        // The linear outputs apply the map on request.
        let linear = DecodeOptions { output: OutputFormat::LinearRgbF32, apply_gain_table_map: true, ..o };
        for o in [
            linear.clone(),
            DecodeOptions { demosaic: Demosaic::HalfSize, exposure: -0.7, ..linear.clone() },
            DecodeOptions { region: Some(region), chroma_noise_reduction: 0.5, ..linear.clone() },
        ] {
            let cpu =
                raw.decode(DecodeOptions { backend: Backend::Cpu, allow_software_gpu: false, ..o.clone() }).unwrap();
            let gpu = raw.decode(o.clone()).unwrap();
            let (a, b) = (cpu.as_f32().unwrap(), gpu.as_f32().unwrap());
            let off = a.iter().zip(b).filter(|(x, y)| (*x - *y).abs() > 2e-3).count();
            assert!(off * 500 <= a.len(), "curve {curve} orientation {orientation}: {off} linear samples far off");
            let without = raw.decode(DecodeOptions { apply_gain_table_map: false, ..o.clone() }).unwrap();
            assert!(without.as_f32().unwrap() != b);
            let held = raw.decode(DecodeOptions { output: OutputFormat::GpuLinearRgbF32, ..o }).unwrap();
            assert_eq!(held.download().unwrap().as_f32().map(<[f32]>::len), Some(b.len()));
        }
    }
}

/// Neutral highlights on the GPU match the CPU, for each demosaic the GPU has.
#[test]
fn gpu_neutral_highlights_match_cpu() {
    if !flashraw::gpu_available() {
        fixtures::skip("gpu pipeline", "no GPU adapter");
        return;
    }
    // A white level inside the scene's range and a strong red balance.
    let bytes = gain_map_dng(false, 1);
    let mut bytes = bytes;
    let entry = [0x1D, 0xC6, 4, 0, 1, 0, 0, 0];
    let at = bytes.windows(8).position(|w| w == entry).expect("WhiteLevel entry") + 8;
    bytes[at..at + 4].copy_from_slice(&24000u32.to_le_bytes());
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    for demosaic in [Demosaic::Bilinear, Demosaic::HalfSize, Demosaic::Ahd, Demosaic::EdgeAware] {
        let o = DecodeOptions {
            demosaic,
            highlights: flashraw::Highlights::Neutral,
            tone: flashraw::Tone::Linear,
            ..DecodeOptions::new(OutputFormat::Rgb16)
        };
        let cpu = raw.decode(DecodeOptions { backend: Backend::Cpu, allow_software_gpu: false, ..o.clone() }).unwrap();
        let gpu = raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..o.clone() }).unwrap();
        assert!(gpu.stats.stage_ms(Stage::GpuCompute) > 0.0, "{demosaic:?}: not run on the GPU");
        let (a, b) = (cpu.as_u16().unwrap(), gpu.as_u16().unwrap());
        let off = a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 200).count();
        assert!(off * 200 <= a.len(), "{demosaic:?}: {off} samples far off");
        let clip = raw.decode(DecodeOptions {
            highlights: flashraw::Highlights::Clip,
            backend: Backend::Cpu,
            allow_software_gpu: false,
            ..o
        });
        assert!(clip.unwrap().as_u16().unwrap() != a, "{demosaic:?}: neutral changed nothing here");
    }
}
