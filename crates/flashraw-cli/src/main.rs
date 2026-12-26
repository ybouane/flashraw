//! `flashraw` command-line tool.

mod crops;
mod exposure;
mod output;
mod probe;

use clap::{Args, Parser, Subcommand};
use flashraw::lens::{LensCorrectionOptions, LensCrop, LensPolicy, Resampling};
use flashraw::{
    Backend, CameraProfile, ColorSpace, CorruptionPolicy, DecodeOptions, Demosaic, FlashRaw, Highlights, Limits,
    NoiseReduction, OpenOptions, OutputFormat, OutputProfile, Rect, RenderingIntent, Tone, WhiteBalanceMode,
};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "flashraw", version, about = "Fast RAW image decoder", propagate_version = true)]
struct Cli {
    /// Largest decoded image allowed, in samples (width x height x components). Default:
    /// 320 million; raise it for 400 MP multi-shot files and large linear DNGs.
    #[arg(long, global = true, value_name = "N")]
    max_samples: Option<u64>,
    /// Largest result of a decode, in pixels. Default: no limit of its own.
    #[arg(long, global = true, value_name = "N")]
    max_output_pixels: Option<u64>,
    /// Largest estimated working memory of a decode, in bytes. Default: no limit.
    #[arg(long, global = true, value_name = "BYTES")]
    max_memory: Option<u64>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct DecodeArgs {
    /// Backend: auto, cpu, simd, gpu.
    #[arg(long, default_value = "auto")]
    backend: String,
    /// With `--backend gpu`: run even on a software adapter (llvmpipe, SwiftShader, WARP),
    /// which is refused by default because it is slower than the CPU backend.
    #[arg(long)]
    allow_software_gpu: bool,
    /// What to produce: rgba8 or rgb16 (a finished photo); linear-rgb, linear-rgb16 or
    /// linear-rgb-f16 (linear light); raw-u16, raw-f32 or normalized (sensor data). Required
    /// by `decode`; `benchmark` uses raw-u16 when absent. Settings that do not apply to the
    /// output are an error.
    #[arg(long)]
    output: Option<String>,
    /// Decode only a region: x,y,width,height (sensor coordinates).
    #[arg(long, value_parser = parse_rect)]
    region: Option<Rect>,
    /// Decode a single tile/strip by index.
    #[arg(long)]
    tile: Option<usize>,
    /// Worker threads (default: all cores).
    #[arg(long)]
    threads: Option<usize>,
    /// Demosaic for RGB outputs: bilinear, half, edge-aware, ahd, ppg, rcd, auto (the default: AHD on Bayer, edge-aware on X-Trans, else bilinear).
    #[arg(long, default_value = "auto")]
    demosaic: String,
    /// Clipped highlights of RGB outputs: auto (the default, today clip), clip, neutral, blend,
    /// reconstruct.
    #[arg(long, default_value = "auto")]
    highlights: String,
    /// Tone of the display outputs (rgba8, rgb16): standard (their default: the camera's
    /// brightness offset, from the DNG baseline exposure or the camera database, and an S-curve
    /// for a natural photographic look), linear (no tone curve).
    #[arg(long, default_value = "auto")]
    tone: String,
    /// White balance of RGB outputs: as-shot, daylight (D65 from the colour matrix), auto (refine the
    /// camera's over near-neutral areas).
    #[arg(long, default_value = "as-shot")]
    white_balance: String,
    /// Red,green,blue multipliers of the camera RGB, replacing --white-balance (e.g. 2.1,1,1.6).
    #[arg(long, value_name = "R,G,B", value_parser = parse_multipliers)]
    wb_multipliers: Option<[f32; 3]>,
    /// Smoothing of --demosaic edge-aware: auto (from the frame's noise), off, low, medium, high.
    #[arg(long, default_value = "auto")]
    noise_reduction: String,
    /// Luma (brightness) noise reduction of RGB outputs, 0 (none) to 1.
    #[arg(long, default_value_t = 0.0, value_name = "0..1")]
    luma_noise_reduction: f32,
    /// Chroma (colour) noise reduction of RGB outputs, 0 (none) to 1; 0.5 is the usual default
    /// of raw developers.
    #[arg(long, default_value_t = 0.0, value_name = "0..1")]
    chroma_noise_reduction: f32,
    /// Correct the lateral chromatic aberration of Bayer frames (RGB outputs).
    #[arg(long)]
    chromatic_aberration: bool,
    /// Do not apply DNG opcode lists (bad pixels, lens shading, ...).
    #[arg(long)]
    no_opcodes: bool,
    /// RGB outputs: correct the lens from the file's own calibration. "all" (the default when
    /// the flag is given alone) or a list of distortion, ca, vignetting.
    #[arg(long, value_name = "PARTS", num_args = 0..=1, default_missing_value = "all", require_equals = true)]
    lens_correction: Option<String>,
    /// With --lens-correction: on (correct everything asked for, the default), camera (only
    /// what the camera corrected in its own picture) or off.
    #[arg(long, default_value = "on", requires = "lens_correction")]
    lens_policy: String,
    /// With --lens-correction: preserve (same size), auto (crop to the recorded area) or expand
    /// (keep the whole field of view).
    #[arg(long, default_value = "preserve", requires = "lens_correction")]
    lens_crop: String,
    /// With --lens-correction: bilinear, bicubic or lanczos3.
    #[arg(long, default_value = "bicubic", requires = "lens_correction")]
    lens_resampling: String,
    /// With --lens-correction: strengths of distortion, aberration and vignetting (0 to 2).
    #[arg(long, value_name = "D,CA,V", requires = "lens_correction", value_parser = parse_multipliers_or_zero)]
    lens_strength: Option<[f32; 3]>,
    /// With --lens-correction: also apply interpretations samples do not confirm.
    #[arg(long, requires = "lens_correction")]
    lens_experimental: bool,
    /// Linear float outputs: apply the file's DNG gain table map (the display outputs apply it
    /// anyway). The baseline exposure and tone curve are left to you.
    #[arg(long)]
    gain_table_map: bool,
    /// RGB outputs: exposure in EV, applied to linear values before encoding.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    exposure: f32,
    /// RGB outputs: linear value mapped to black (after exposure).
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    black_point: f32,
    /// RGB outputs: linear value mapped to white (after exposure).
    #[arg(long, default_value_t = 1.0)]
    white_point: f32,
    /// Fail on truncated or corrupt sensor data instead of zero-filling what is missing
    /// (with a warning, the default).
    #[arg(long)]
    strict: bool,
    /// RGB outputs of files whose sensor data cannot be decoded (unsupported compression):
    /// write the embedded full-size preview instead of failing (reported as a warning and
    /// as `"source": "preview"` with --json).
    #[arg(long)]
    preview_fallback: bool,
    /// RGB outputs: colour space: srgb (default), display-p3, adobe-rgb, prophoto, rec2020.
    /// TIFF and JPEG files carry the matching ICC profile.
    #[arg(long, default_value = "srgb")]
    color_space: String,
    /// RGB display outputs (rgba8, rgb16): convert to this ICC profile instead of
    /// --color-space and embed it in TIFF and JPEG files. Profiles with lookup tables use a
    /// second, slower pass.
    #[arg(long, value_name = "FILE.icc")]
    output_profile: Option<PathBuf>,
    /// Rendering intent for --output-profile: perceptual, relative, saturation, absolute.
    #[arg(long, default_value = "perceptual")]
    intent: String,
    /// Black point compensation for --output-profile.
    #[arg(long)]
    bpc: bool,
    /// RGB outputs: render with a DNG camera profile: a .dcp file, or `embedded` for the
    /// profile stored in the DNG being decoded (an error when it has none). Replaces the
    /// file's colour matrices and applies the profile's hue/sat map, look table and tone
    /// curve. CPU only.
    #[arg(long, value_name = "FILE.dcp|embedded")]
    camera_profile: Option<String>,
    /// Print per-stage timings.
    #[arg(long)]
    profile: bool,
    /// Machine-readable output.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show a summary of a RAW file.
    Info {
        files: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print all metadata as JSON.
    DumpMetadata { file: PathBuf },
    /// Decode sensor data (or RGB) to a file. Format from --format or extension:
    /// .raw (u16 LE samples; half-float bits for linear-rgb-f16), .pgm/.ppm (16-bit Netpbm),
    /// .tif/.tiff (16-bit), .jpg (rgba8).
    Decode {
        file: PathBuf,
        out: PathBuf,
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        args: DecodeArgs,
    },
    /// Extract the largest embedded preview.
    Preview { file: PathBuf, out: PathBuf },
    /// Extract the smallest embedded preview (thumbnail).
    Thumbnail { file: PathBuf, out: PathBuf },
    /// Write the EXIF metadata as a standalone TIFF stream (IFD0, EXIF, GPS, maker note) for other
    /// EXIF tools.
    Exif { file: PathBuf, out: PathBuf },
    /// Write the XMP packet (XML).
    Xmp { file: PathBuf, out: PathBuf },
    /// Benchmark decoding.
    Benchmark {
        files: Vec<PathBuf>,
        #[arg(long, default_value_t = 5)]
        iterations: usize,
        #[command(flatten)]
        args: DecodeArgs,
    },
    /// Decode and print hashes and geometry of the decoded data (for regression testing).
    Verify {
        files: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
        /// Also write raw u16 samples to `<file>.flashraw.u16` next to the output dir.
        #[arg(long)]
        dump_dir: Option<PathBuf>,
        /// Fail on truncated or corrupt sensor data instead of recovering it (recovered
        /// files report `incomplete` and `warnings`).
        #[arg(long)]
        strict: bool,
    },
    /// List supported formats and compression modes.
    Supported {
        #[arg(long)]
        json: bool,
    },
    /// Camera database tooling.
    #[command(subcommand)]
    CameraDb(CameraDbCmd),
}

#[derive(Subcommand)]
enum CameraDbCmd {
    /// Validate the database file.
    Validate {
        #[arg(default_value = "crates/flashraw-camera-db/data/cameras.json")]
        db: PathBuf,
    },
    /// Re-normalise (load, sort and rewrite) the database file.
    Generate {
        #[arg(default_value = "crates/flashraw-camera-db/data/cameras.json")]
        db: PathBuf,
    },
    /// Compare two database files.
    Compare { a: PathBuf, b: PathBuf },
    /// Show statistics of the compiled-in database.
    Stats,
    /// Coverage report: entries per make by the kinds of data they carry and by sample files.
    Coverage {
        #[arg(default_value = "crates/flashraw-camera-db/data/cameras.json")]
        db: PathBuf,
    },
    /// Measure the camera's own image area from files (JSON lines): active area, resolved
    /// default crop and its source, recorded image size, embedded full-size JPEG size.
    /// Aggregated into `image_crops` entries by tools/camera_db_crops.py.
    Crops {
        files: Vec<PathBuf>,
        /// Locate the embedded full-size JPEG inside the active area by matching it
        /// against the developed raw data.
        #[arg(long)]
        register: bool,
        /// Also decode to RGBA8 (half size) and report the output dimensions.
        #[arg(long)]
        rgba: bool,
    },
    /// Measure the brightness offset of the camera's rendering from its embedded JPEG (JSON
    /// lines): the stops that, before the standard tone, match FlashRaw's mid-tones to the
    /// JPEG's. Aggregated into `exposures` entries by tools/camera_db/exposure.py.
    Exposure { files: Vec<PathBuf> },
    /// Report what each file states (geometry, CFA, levels, colour matrices, masked areas),
    /// its sample statistics and its database entry (JSON lines). Used by
    /// tools/camera_db/rederive.py.
    Probe { files: Vec<PathBuf> },
}

fn parse_rect(s: &str) -> Result<Rect, String> {
    let v: Vec<u32> = s
        .split(',')
        .map(|x| x.trim().parse().map_err(|_| format!("invalid number in {s:?}")))
        .collect::<Result<_, _>>()?;
    if v.len() != 4 {
        return Err("expected x,y,width,height".into());
    }
    Ok(Rect::new(v[0], v[1], v[2], v[3]))
}

fn policy(strict: bool) -> CorruptionPolicy {
    if strict { CorruptionPolicy::Strict } else { CorruptionPolicy::Recover }
}

fn decode_options(a: &DecodeArgs, raw: Option<&FlashRaw<'_>>) -> Result<DecodeOptions, String> {
    let camera_profile = match a.camera_profile.as_deref() {
        None => None,
        Some("embedded") => match raw {
            Some(r) => Some(
                r.embedded_camera_profile()
                    .ok_or("--camera-profile embedded: the file has no embedded camera profile")?,
            ),
            None => return Err("--camera-profile embedded is not supported here; pass a .dcp file".into()),
        },
        Some(p) => {
            let bytes = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
            Some(CameraProfile::from_dcp(&bytes).map_err(|e| format!("{p}: {e}"))?)
        }
    };
    let output_profile = match &a.output_profile {
        Some(p) => {
            let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            let intent = RenderingIntent::parse(&a.intent).ok_or_else(|| format!("unknown intent {:?}", a.intent))?;
            Some(OutputProfile::new(bytes).with_intent(intent).with_black_point_compensation(a.bpc))
        }
        None => None,
    };
    Ok(DecodeOptions {
        color_space: ColorSpace::parse(&a.color_space)
            .ok_or_else(|| format!("unknown color space {:?}", a.color_space))?,
        output_profile,
        backend: Backend::parse(&a.backend).ok_or_else(|| format!("unknown backend {:?}", a.backend))?,
        allow_software_gpu: a.allow_software_gpu,
        output: match &a.output {
            Some(o) => OutputFormat::parse(o).ok_or_else(|| format!("unknown output {o:?}"))?,
            None => OutputFormat::RawU16,
        },
        limits: limits(),
        threads: a.threads,
        region: a.region,
        demosaic: Demosaic::parse(&a.demosaic).ok_or_else(|| format!("unknown demosaic {:?}", a.demosaic))?,
        highlights: Highlights::parse(&a.highlights).ok_or_else(|| format!("unknown highlights {:?}", a.highlights))?,
        tone: Tone::parse(&a.tone).ok_or_else(|| format!("unknown tone {:?}", a.tone))?,
        white_balance: WhiteBalanceMode::parse(&a.white_balance)
            .ok_or_else(|| format!("unknown white balance {:?}", a.white_balance))?,
        white_balance_multipliers: a.wb_multipliers,
        noise_reduction: NoiseReduction::parse(&a.noise_reduction)
            .ok_or_else(|| format!("unknown noise reduction {:?}", a.noise_reduction))?,
        luma_noise_reduction: a.luma_noise_reduction,
        chroma_noise_reduction: a.chroma_noise_reduction,
        chromatic_aberration: a.chromatic_aberration,
        apply_opcodes: !a.no_opcodes,
        lens_correction: lens_options(a)?,
        apply_gain_table_map: a.gain_table_map,
        corruption_policy: policy(a.strict),
        exposure: a.exposure,
        black_point: a.black_point,
        white_point: a.white_point,
        preview_fallback: a.preview_fallback,
        camera_profile,
        ..DecodeOptions::new(OutputFormat::RawU16)
    })
}

fn lens_options(a: &DecodeArgs) -> Result<Option<LensCorrectionOptions>, String> {
    let Some(parts) = &a.lens_correction else { return Ok(None) };
    let mut o = LensCorrectionOptions::default();
    if parts != "all" {
        (o.distortion, o.chromatic_aberration, o.vignetting) = (false, false, false);
        for part in parts.split(',') {
            match part.trim() {
                "distortion" => o.distortion = true,
                "ca" | "chromatic-aberration" => o.chromatic_aberration = true,
                "vignetting" => o.vignetting = true,
                other => return Err(format!("unknown lens correction {other:?} (distortion, ca, vignetting)")),
            }
        }
    }
    o.policy =
        LensPolicy::from_name(&a.lens_policy).ok_or_else(|| format!("unknown lens policy {:?}", a.lens_policy))?;
    o.crop = LensCrop::from_name(&a.lens_crop).ok_or_else(|| format!("unknown lens crop {:?}", a.lens_crop))?;
    o.resampling = Resampling::from_name(&a.lens_resampling)
        .ok_or_else(|| format!("unknown lens resampling {:?}", a.lens_resampling))?;
    if let Some([d, c, v]) = a.lens_strength {
        (o.distortion_strength, o.chromatic_aberration_strength, o.vignetting_strength) = (d, c, v);
    }
    o.allow_experimental = a.lens_experimental;
    Ok(Some(o))
}

fn parse_multipliers_or_zero(s: &str) -> Result<[f32; 3], String> {
    let v: Vec<f32> =
        s.split(',').map(|t| t.trim().parse::<f32>().map_err(|e| format!("{t:?}: {e}"))).collect::<Result<_, _>>()?;
    match v[..] {
        [d, c, v] => Ok([d, c, v]),
        _ => Err("expected three numbers D,CA,V".into()),
    }
}

fn parse_multipliers(s: &str) -> Result<[f32; 3], String> {
    let v: Vec<f32> =
        s.split(',').map(|t| t.trim().parse::<f32>().map_err(|e| format!("{t:?}: {e}"))).collect::<Result<_, _>>()?;
    match v[..] {
        [r, g, b] if [r, g, b].iter().all(|x| x.is_finite() && *x > 0.0) => Ok([r, g, b]),
        _ => Err("expected three positive numbers R,G,B".into()),
    }
}

fn main() -> ExitCode {
    // Behave like a normal Unix tool when piped into `head` etc.: exit quietly on
    // EPIPE instead of panicking in `println!`.
    #[cfg(unix)]
    // SAFETY: restoring the default SIGPIPE disposition at startup, before any threads exist.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

/// The limits of `--max-samples`, set once at start.
static LIMITS: std::sync::OnceLock<Limits> = std::sync::OnceLock::new();

fn limits() -> Limits {
    LIMITS.get().copied().unwrap_or_default()
}

fn open(path: &PathBuf) -> Result<FlashRaw<'static>, String> {
    FlashRaw::open_path_with_options(path, OpenOptions::default().with_limits(limits()))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let mut limits = Limits::default();
    if let Some(n) = cli.max_samples {
        limits = limits.with_max_samples(n);
    }
    if let Some(n) = cli.max_output_pixels {
        limits = limits.with_max_output_pixels(n);
    }
    if let Some(n) = cli.max_memory {
        limits = limits.with_max_memory(n);
    }
    let _ = LIMITS.set(limits);
    match cli.cmd {
        Cmd::Info { files, json } => {
            let mut failed = false;
            for f in &files {
                match open(f) {
                    Ok(raw) => {
                        if json {
                            println!("{}", output::info_json(f, &raw));
                        } else {
                            output::print_info(f, &raw);
                        }
                    }
                    Err(e) => {
                        failed = true;
                        if json {
                            println!("{}", serde_json::json!({"file": f, "error": e}));
                        } else {
                            eprintln!("{e}");
                        }
                    }
                }
            }
            Ok(if failed { ExitCode::from(2) } else { ExitCode::SUCCESS })
        }
        Cmd::DumpMetadata { file } => {
            let raw = open(&file)?;
            let v = serde_json::json!({
                "metadata": raw.metadata(),
                "frame": output::frame_info_json(raw.frame_info()),
                "capabilities": raw.capabilities(),
                "units": raw.units().len(),
            });
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Decode { file, out, format, args } => {
            if args.output.is_none() {
                return Err("--output is required: rgba8 or rgb16 for a finished photo, linear-rgb[-f16] for linear \
                            light, raw-u16 for the sensor data"
                    .into());
            }
            let raw = open(&file)?;
            let opts = decode_options(&args, Some(&raw))?;
            let frame = match args.tile {
                Some(t) => raw.decode_tile(t, opts),
                None => raw.decode(opts),
            }
            .map_err(|e| format!("{}: {e}", file.display()))?;
            for w in frame.warnings() {
                eprintln!("warning: {}: {w}", file.display());
            }
            for note in frame.lens_correction.iter().flat_map(|r| &r.notes) {
                eprintln!("lens correction: {note}");
            }
            if let Some(why) = frame.white_balance_ignored {
                eprintln!("white balance: kept the camera's: {why}");
            }
            let fmt = format
                .or_else(|| out.extension().map(|e| e.to_string_lossy().to_lowercase()))
                .unwrap_or_else(|| "raw".into());
            output::write_frame(&frame, &out, &fmt)?;
            if args.profile {
                output::print_profile(&frame);
            }
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"width": frame.width, "height": frame.height, "cpp": frame.cpp, "stats": frame.stats,
                        "color_space": frame.color_space.name(), "icc_profile_bytes": frame.icc_profile().map(<[u8]>::len),
                        "white_balance": frame.white_balance, "white_balance_applied": frame.white_balance_applied,
                        "white_balance_ignored": frame.white_balance_ignored,
                        "source": frame.source.name(), "incomplete": frame.is_incomplete(), "warnings": output::warnings_json(frame.warnings()),
                        "lens_correction": frame.lens_correction.as_ref().map(output::lens_report_json),
                        "opcodes": frame.opcodes})
                );
            } else {
                eprintln!("wrote {} ({}x{}x{})", out.display(), frame.width, frame.height, frame.cpp);
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Preview { file, out } => {
            let raw = open(&file)?;
            let p = raw.preview().cloned().ok_or("file has no embedded preview")?;
            output::write_preview(&raw, &p, &out)?;
            eprintln!("wrote {} ({}x{} {:?})", out.display(), p.width, p.height, p.encoding);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Thumbnail { file, out } => {
            let raw = open(&file)?;
            let p = raw.thumbnail().cloned().ok_or("file has no embedded thumbnail")?;
            output::write_preview(&raw, &p, &out)?;
            eprintln!("wrote {} ({}x{} {:?})", out.display(), p.width, p.height, p.encoding);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Exif { file, out } => {
            let raw = open(&file)?;
            let exif = raw.exif_bytes().ok_or("file has no EXIF metadata")?;
            std::fs::write(&out, exif).map_err(|e| format!("{}: {e}", out.display()))?;
            eprintln!("wrote {} ({} bytes)", out.display(), exif.len());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Xmp { file, out } => {
            let raw = open(&file)?;
            let xmp = raw.xmp_bytes().ok_or("file has no XMP metadata")?;
            std::fs::write(&out, xmp).map_err(|e| format!("{}: {e}", out.display()))?;
            eprintln!("wrote {} ({} bytes)", out.display(), xmp.len());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Benchmark { files, iterations, args } => {
            let opts = decode_options(&args, None)?;
            for f in &files {
                output::benchmark(f, &opts, iterations.max(1), args.json)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Verify { files, json, dump_dir, strict } => {
            let mut failed = false;
            for f in &files {
                let r = output::verify(f, dump_dir.as_deref(), policy(strict));
                if r.get("error").is_some() {
                    failed = true;
                }
                if json {
                    println!("{r}");
                } else {
                    println!("{}", serde_json::to_string_pretty(&r).unwrap());
                }
            }
            Ok(if failed { ExitCode::from(2) } else { ExitCode::SUCCESS })
        }
        Cmd::Supported { json } => {
            output::supported(json);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::CameraDb(c) => camera_db(c),
    }
}

fn camera_db(c: CameraDbCmd) -> Result<ExitCode, String> {
    use flashraw_camera_db::tooling::*;
    match c {
        CameraDbCmd::Validate { db } => {
            let d = load_db(&db)?;
            let problems = validate(&d);
            for p in &problems {
                println!("{p}");
            }
            println!(
                "{} cameras, {} fallback matrices, {} alias groups, {} size rules, {} problems",
                d.cameras.len(),
                d.matrices.len(),
                d.model_aliases.len(),
                d.size_rules.len(),
                problems.len()
            );
            Ok(if problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
        }
        CameraDbCmd::Generate { db } => {
            let d = load_db(&db)?;
            write_db(&db, &d)?;
            println!(
                "rewrote {} ({} cameras); rebuild to regenerate the compiled tables",
                db.display(),
                d.cameras.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Compare { a, b } => {
            let diffs = compare(&load_db(&a)?, &load_db(&b)?);
            for d in &diffs {
                println!("{d}");
            }
            println!("{} differences", diffs.len());
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Crops { files, register, rgba } => {
            for f in &files {
                println!("{}", crops::measure(f, register, rgba));
            }
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Exposure { files } => {
            for f in &files {
                println!("{}", exposure::measure(f));
            }
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Coverage { db } => {
            for l in coverage(&load_db(&db)?) {
                println!("{l}");
            }
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Probe { files } => {
            for f in &files {
                println!("{}", probe::probe(f));
            }
            Ok(ExitCode::SUCCESS)
        }
        CameraDbCmd::Stats => {
            let all = flashraw_camera_db::all();
            let mut makes = std::collections::BTreeMap::<&str, usize>::new();
            for c in all {
                *makes.entry(c.canonical_make).or_default() += 1;
            }
            println!(
                "{} entries, {} fallback matrices, {} alias groups, {} size rules",
                all.len(),
                flashraw_camera_db::MATRICES.len(),
                flashraw_camera_db::ALIAS_GROUPS.len(),
                flashraw_camera_db::SIZE_RULES.len()
            );
            for (m, n) in makes {
                println!("  {m:24} {n}");
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}
