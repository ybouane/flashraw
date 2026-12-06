//! Lens correction end to end, on synthetic DNGs with warp and vignetting opcodes.

use flashraw::lens::{CorrectionStatus, LensCorrectionOptions, LensCrop, LensPolicy, LensSource, LensStep, Resampling};
use flashraw::{Backend, DecodeOptions, Demosaic, Error, FlashRaw, OpcodeState, OutputFormat, RawFrame, Rect};

mod common;
use common::synthetic::dng_with;

const W: u32 = 192;
const H: u32 = 128;

/// The opcode list in `tag` holding `(id, flags, parameters)` entries.
fn list_tag(tag: u16, ops: &[(u32, u32, Vec<u8>)]) -> (u16, u16, u32, Vec<u8>) {
    let mut list = (ops.len() as u32).to_be_bytes().to_vec();
    for (id, flags, body) in ops {
        for v in [*id, 0x0103_0000, *flags, body.len() as u32] {
            list.extend(v.to_be_bytes());
        }
        list.extend(body);
    }
    (tag, 7, list.len() as u32, list)
}

const REQUIRED: u32 = 0;
const OPTIONAL: u32 = 1;
const PREVIEW_SKIPPABLE: u32 = 2;

/// `OpcodeList3` holding optional `(id, parameters)` entries.
fn opcode_list(ops: &[(u32, Vec<u8>)]) -> (u16, u16, u32, Vec<u8>) {
    let ops: Vec<_> = ops.iter().map(|(id, body)| (*id, OPTIONAL, body.clone())).collect();
    list_tag(0xC74E, &ops)
}

fn doubles(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_bits().to_be_bytes()).collect()
}

/// A WarpRectilinear of three planes with the radial coefficients `k` and a centred axis.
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

fn file(ops: &[(u32, Vec<u8>)]) -> Vec<u8> {
    dng_with(W, H, 2, &[0, 1, 1, 2], 0.0, &[opcode_list(ops)])
}

fn options(lens: Option<LensCorrectionOptions>) -> DecodeOptions {
    DecodeOptions {
        lens_correction: lens,
        demosaic: Demosaic::Bilinear,
        backend: Backend::Cpu,
        ..DecodeOptions::new(OutputFormat::LinearRgbF32)
    }
}

fn decode(bytes: &[u8], opts: DecodeOptions) -> RawFrame {
    FlashRaw::open(bytes).unwrap().decode(opts).unwrap()
}

fn pixels(f: &RawFrame) -> &[f32] {
    f.as_f32().unwrap()
}

fn zoom(k0: f64) -> (u32, Vec<u8>) {
    warp([[k0, 0.0, 0.0, 0.0]; 3])
}

fn bilinear() -> LensCorrectionOptions {
    LensCorrectionOptions { resampling: Resampling::Bilinear, ..Default::default() }
}

#[test]
fn optional_warps_apply_only_on_request() {
    let bytes = file(&[zoom(0.9)]);
    let plain = file(&[]);
    // Without the option the warp is ignored, as before.
    assert!(pixels(&decode(&bytes, options(None))) == pixels(&decode(&plain, options(None))));
    let flat = decode(&bytes, options(None));
    assert!(flat.lens_correction.is_none());
    let f = decode(&bytes, options(Some(bilinear())));
    let report = f.lens_correction.clone().unwrap();
    assert_eq!(report.source, Some(LensSource::DngOpcodes));
    assert!(report.distortion && !report.chromatic_aberration && !report.vignetting);
    assert_eq!((report.area, report.invalid_pixels), ([0, 0, W.into(), H.into()], 0));
    assert_eq!((f.width, f.height), (W, H));
    // The warp k0 = 0.9 samples c + 0.9 (p - c): compare with that resampling of the
    // uncorrected image.
    let src = pixels(&flat);
    let (cx, cy) = (f64::from(W - 1) / 2.0, f64::from(H - 1) / 2.0);
    let mut worst = 0.0f32;
    for y in 2..H - 2 {
        for x in 2..W - 2 {
            let (sx, sy) = (cx + 0.9 * (f64::from(x) - cx), cy + 0.9 * (f64::from(y) - cy));
            let (ix, iy) = (sx as usize, sy as usize);
            let (fx, fy) = ((sx - ix as f64) as f32, (sy - iy as f64) as f32);
            for c in 0..3 {
                let at = |x: usize, y: usize| src[(y * W as usize + x) * 3 + c];
                let top = at(ix, iy) * (1.0 - fx) + at(ix + 1, iy) * fx;
                let bottom = at(ix, iy + 1) * (1.0 - fx) + at(ix + 1, iy + 1) * fx;
                let want = top * (1.0 - fy) + bottom * fy;
                worst = worst.max((pixels(&f)[((y * W + x) * 3) as usize + c] - want).abs());
            }
        }
    }
    assert!(worst < 2e-4, "{worst}");
}

#[test]
fn an_identity_warp_changes_nothing() {
    let bytes = file(&[zoom(1.0)]);
    let f = decode(&bytes, options(Some(bilinear())));
    let flat = decode(&bytes, options(None));
    let worst = pixels(&f).iter().zip(pixels(&flat)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst < 1e-6, "{worst}");
    let report = f.lens_correction.unwrap();
    assert!(!report.distortion);
    assert!(report.notes.iter().any(|n| n.starts_with("distortion not corrected")), "{:?}", report.notes);
}

#[test]
fn per_plane_warps_correct_aberration_alone() {
    let bytes = file(&[warp([[1.02, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.98, 0.0, 0.0, 0.0]])]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let found = raw.lens_corrections(&Default::default());
    assert_eq!(found.chromatic_aberration.status, CorrectionStatus::Available);
    assert_eq!(found.distortion.status, CorrectionStatus::NotPresent);
    let [LensStep::Warp(w)] = &found.model.steps[..] else { panic!("{:?}", found.model) };
    assert!(w.has_aberration() && !w.distorts());
    let flat = decode(&bytes, options(None));
    let f = decode(&bytes, options(Some(bilinear())));
    // Green stays, red and blue move.
    let channel = |p: &[f32], c: usize| p.iter().skip(c).step_by(3).copied().collect::<Vec<_>>();
    let differs =
        |c: usize| channel(pixels(&f), c).iter().zip(channel(pixels(&flat), c)).any(|(a, b)| (a - b).abs() > 1e-3);
    assert!(differs(0) && !differs(1) && differs(2));
    // Switched off, nothing moves.
    let off = LensCorrectionOptions { chromatic_aberration: false, ..bilinear() };
    let g = decode(&bytes, options(Some(off)));
    assert!(pixels(&g).iter().zip(pixels(&flat)).all(|(a, b)| (a - b).abs() < 1e-6));
}

#[test]
fn vignetting_follows_the_lens_setting_when_given() {
    let bytes = file(&[vignette(0.5)]);
    let plain = file(&[]);
    let flat = decode(&plain, options(None));
    // The opcode is part of the default decode.
    let default = decode(&bytes, options(None));
    assert!(pixels(&default) != pixels(&flat));
    // Asked for through the lens options, it is the same correction.
    let on = decode(&bytes, options(Some(bilinear())));
    assert!(on.lens_correction.as_ref().unwrap().vignetting);
    let worst = pixels(&on).iter().zip(pixels(&default)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst < 2e-3, "{worst}");
    // Switched off there, it is left out.
    let off = LensCorrectionOptions { vignetting: false, ..bilinear() };
    let off = decode(&bytes, options(Some(off)));
    assert!(pixels(&off).iter().zip(pixels(&flat)).all(|(a, b)| (a - b).abs() < 1e-6));
    // Half strength lies in between.
    let half = LensCorrectionOptions { vignetting_strength: 0.5, ..bilinear() };
    let half = decode(&bytes, options(Some(half)));
    let corner = 0;
    assert!(pixels(&flat)[corner] < pixels(&half)[corner] && pixels(&half)[corner] < pixels(&on)[corner]);
}

#[test]
fn crop_policies() {
    // k0 = 1.1 reaches outside the sensor, k0 = 0.9 leaves part of it unused.
    let outwards = file(&[zoom(1.1)]);
    let with = |crop| options(Some(LensCorrectionOptions { crop, ..bilinear() }));
    let keep = decode(&outwards, with(LensCrop::PreserveCanvas));
    assert_eq!((keep.width, keep.height), (W, H));
    assert!(keep.lens_correction.as_ref().unwrap().invalid_pixels > 0);
    let auto = decode(&outwards, with(LensCrop::AutoCrop));
    let report = auto.lens_correction.clone().unwrap();
    assert!(auto.width < W && auto.height < H && auto.width > W / 2);
    assert_eq!(report.invalid_pixels, 0);
    assert_eq!(report.area[2..], [i64::from(auto.width), i64::from(auto.height)]);
    let inwards = file(&[zoom(0.9)]);
    let wide = decode(&inwards, with(LensCrop::ExpandCanvas));
    let report = wide.lens_correction.clone().unwrap();
    assert!(wide.width > W && wide.height > H, "{}x{}", wide.width, wide.height);
    assert!(report.area[0] < 0 && report.area[1] < 0);
    assert_eq!(pixels(&wide).len(), (wide.width * wide.height * 3) as usize);
}

#[test]
fn regions_and_half_size() {
    let bytes = file(&[vignette(0.3), zoom(0.95)]);
    let full = decode(&bytes, options(Some(bilinear())));
    let region = Rect::new(40, 20, 64, 48);
    let part = decode(&bytes, DecodeOptions { region: Some(region), ..options(Some(bilinear())) });
    assert_eq!((part.width, part.height, part.origin), (64, 48, (40, 20)));
    for y in 0..48 {
        let a = &pixels(&part)[y * 64 * 3..][..64 * 3];
        let b = &pixels(&full)[((y + 20) * W as usize + 40) * 3..][..64 * 3];
        // The grid of the region starts elsewhere: equal within its interpolation.
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4), "row {y}");
    }
    let half = decode(&bytes, DecodeOptions { demosaic: Demosaic::HalfSize, ..options(Some(bilinear())) });
    assert_eq!((half.width, half.height), (W / 2, H / 2));
    assert!(half.lens_correction.unwrap().distortion);
    // Display outputs go through the same pass.
    let rgba =
        decode(&bytes, DecodeOptions { lens_correction: Some(bilinear()), ..DecodeOptions::new(OutputFormat::Rgba8) });
    assert_eq!((rgba.width, rgba.height, rgba.cpp), (W, H, 4));
}

#[test]
fn threads_and_filters_agree() {
    let bytes = file(&[zoom(0.93)]);
    for resampling in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
        let lens = LensCorrectionOptions { resampling, ..Default::default() };
        let one = decode(&bytes, DecodeOptions { threads: Some(1), ..options(Some(lens)) });
        let four = decode(&bytes, DecodeOptions { threads: Some(4), ..options(Some(lens)) });
        assert!(pixels(&one) == pixels(&four), "{resampling:?}");
    }
}

#[test]
fn settings_are_checked() {
    let bytes = file(&[zoom(0.9)]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let invalid = |o: DecodeOptions| matches!(raw.decode(o), Err(Error::InvalidArgument(_)));
    let lens = Some(LensCorrectionOptions::default());
    assert!(invalid(DecodeOptions { lens_correction: lens, ..DecodeOptions::new(OutputFormat::RawU16) }));
    assert!(invalid(DecodeOptions { lens_correction: lens, ..DecodeOptions::new(OutputFormat::NormalizedF32) }));
    let bad = LensCorrectionOptions { distortion_strength: 3.0, ..Default::default() };
    assert!(invalid(options(Some(bad))));
    assert!(invalid(DecodeOptions { chromatic_aberration: true, ..options(lens) }));
    let estimate = LensCorrectionOptions { chromatic_aberration: false, ..Default::default() };
    assert!(!invalid(DecodeOptions { chromatic_aberration: true, ..options(Some(estimate)) }));
}

#[test]
fn files_without_calibration_say_so() {
    let bytes = file(&[]);
    let f = decode(&bytes, options(Some(bilinear())));
    let report = f.lens_correction.clone().unwrap();
    assert_eq!(report.source, None);
    assert!(!report.distortion && !report.chromatic_aberration && !report.vignetting);
    assert_eq!(report.notes.len(), 3);
    assert!(pixels(&f) == pixels(&decode(&bytes, options(None))));
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    assert!(raw.lens_sampling_grid(&Default::default(), 16).is_none());
    assert!(raw.lens_corrections(&Default::default()).model.steps.is_empty());
}

#[test]
fn grid_and_external_images() {
    let bytes = file(&[zoom(0.9)]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let grid = raw.lens_sampling_grid(&Default::default(), 16).unwrap();
    assert_eq!((grid.width, grid.height, grid.columns, grid.rows), (W, H, 13, 9));
    let s = grid.source(1, 0.0, 0.0);
    assert!((s[0] - (95.5 - 0.9 * 95.5) as f32).abs() < 1e-3 && (s[1] - (63.5 - 0.9 * 63.5) as f32).abs() < 1e-3);
    let flat = decode(&bytes, options(None));
    let out = flashraw::lens::correct_image(&raw, pixels(&flat), W, H, &bilinear()).unwrap();
    assert_eq!((out.width, out.height), (W, H));
    let decoded = decode(&bytes, options(Some(bilinear())));
    let worst = out.rgb.iter().zip(pixels(&decoded)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst < 2e-4, "{worst}");
    assert!(flashraw::lens::correct_image(&raw, pixels(&flat), W - 1, H, &bilinear()).is_err());
}

/// The same pixels to rounding: one code, in a very few samples, or 2e-6.
fn assert_close(a: &RawFrame, b: &RawFrame, what: &str) {
    let far = match (a.as_u8(), a.as_u16(), a.as_f32()) {
        (Some(x), ..) => {
            let y = b.as_u8().unwrap();
            x.iter().zip(y).any(|(a, b)| a.abs_diff(*b) > 1)
                || x.iter().zip(y).filter(|(a, b)| a != b).count() * 1000 > x.len()
        }
        (_, Some(x), _) => {
            let y = b.as_u16().unwrap();
            x.iter().zip(y).any(|(a, b)| a.abs_diff(*b) > 1)
                || x.iter().zip(y).filter(|(a, b)| a != b).count() * 1000 > x.len()
        }
        (.., Some(x)) => x.iter().zip(pixels(b)).any(|(a, b)| (a - b).abs() > 2e-6),
        _ => unreachable!("the tested outputs"),
    };
    assert!(!far, "{what}: streamed differs from plain");
}

/// The correction streams bands of rows, demosaicing a window of the camera image at a time.
/// With a gain of 1 (and so no warp), the result is the plain develop, for every demosaic,
/// orientation and output, on a frame many bands tall. (To rounding: the plain develop
/// applies the white balance inside the demosaic kernel, the correction after it.)
#[test]
fn streamed_bands_match_a_plain_develop() {
    const TALL: u32 = 1100;
    for orientation in 1..=8u16 {
        let tag = (0x0112, 3u16, 1u32, orientation.to_le_bytes().to_vec());
        let gain = opcode_list(&[vignette(1e-12)]);
        let bytes = dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[tag.clone(), gain]);
        let plain = dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[tag]);
        let demosaics: &[Demosaic] = if orientation == 1 || orientation == 6 {
            &[Demosaic::Bilinear, Demosaic::Ahd, Demosaic::EdgeAware, Demosaic::HalfSize, Demosaic::Ppg, Demosaic::Rcd]
        } else {
            &[Demosaic::Ahd]
        };
        for &demosaic in demosaics {
            for output in [OutputFormat::Rgba8, OutputFormat::Rgb16, OutputFormat::LinearRgbF32] {
                let lens = DecodeOptions { demosaic, output, ..options(Some(bilinear())) };
                let flat = DecodeOptions { demosaic, output, ..options(None) };
                // A DNG's vignetting opcode is part of the decode without the lens options too:
                // the file without it is the reference.
                let a = decode(&bytes, lens);
                let b = decode(&plain, flat);
                assert!(a.lens_correction.as_ref().unwrap().vignetting, "the gain ran");
                assert_eq!((a.width, a.height), (b.width, b.height), "{orientation} {demosaic:?} {output:?}");
                assert_close(&a, &b, &format!("{orientation} {demosaic:?} {output:?}"));
            }
        }
    }
}

/// An empty `FixBadPixelsList`: a pixel opcode that changes nothing and needs the whole image,
/// which keeps the correction on the whole-image path.
fn no_op_pixel_opcode(_w: u32, _h: u32) -> (u32, Vec<u8>) {
    (5, [0u32, 0, 0].iter().flat_map(|v| v.to_be_bytes()).collect())
}

/// The streamed renderer against the whole-image one, for warps with distortion and
/// aberration that move content by many bands, every filter, orientation and crop.
#[test]
fn streamed_warps_match_the_whole_image_path() {
    const TALL: u32 = 900;
    let moved = [[0.82, 0.18, 0.0, 0.0], [0.8, 0.2, 0.0, 0.0], [0.79, 0.21, 0.0, 0.0]];
    let pincushion = [[1.25, -0.22, 0.0, 0.0]; 3];
    for (k, orientation) in [(moved, 1u16), (moved, 6), (moved, 3), (pincushion, 8), (pincushion, 1)] {
        let tag = (0x0112, 3u16, 1u32, orientation.to_le_bytes().to_vec());
        let make = |ops: &[(u32, Vec<u8>)]| dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[tag.clone(), opcode_list(ops)]);
        let streamed = make(&[warp(k)]);
        let whole = make(&[warp(k), no_op_pixel_opcode(W, TALL)]);
        for resampling in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
            for crop in [LensCrop::PreserveCanvas, LensCrop::AutoCrop, LensCrop::ExpandCanvas] {
                let lens = LensCorrectionOptions { resampling, crop, ..Default::default() };
                let o = DecodeOptions {
                    demosaic: Demosaic::Ahd,
                    output: OutputFormat::LinearRgbF32,
                    ..options(Some(lens))
                };
                let (a, b) = (decode(&streamed, o.clone()), decode(&whole, o.clone()));
                let what = format!("{orientation} {resampling:?} {crop:?}");
                assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
                assert_eq!(
                    a.lens_correction.as_ref().unwrap().invalid_pixels,
                    b.lens_correction.as_ref().unwrap().invalid_pixels,
                    "{what}"
                );
                let worst = pixels(&a).iter().zip(pixels(&b)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst < 5e-6, "{what}: {worst}");
            }
        }
        // And the finished photo: the same encoder, so at most a code of rounding apart.
        let o = DecodeOptions { output: OutputFormat::Rgba8, ..options(Some(Default::default())) };
        let (a, b) = (decode(&streamed, o.clone()), decode(&whole, o));
        let (a, b) = (a.as_u8().unwrap(), b.as_u8().unwrap());
        assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1), "{orientation}: rgba8");
    }
}

/// A strong warp on a tall frame: the same pixels for any thread count (each band's window is
/// rebuilt the same way).
#[test]
fn streamed_warps_do_not_depend_on_threads() {
    let bytes = dng_with(W, 1300, 2, &[0, 1, 1, 2], 3.0, &[opcode_list(&[warp([[0.7, 0.3, 0.0, 0.0]; 3])])]);
    let o = DecodeOptions { demosaic: Demosaic::Ahd, output: OutputFormat::Rgb16, ..options(Some(Default::default())) };
    let one = decode(&bytes, DecodeOptions { threads: Some(1), ..o.clone() });
    for threads in [Some(3), None] {
        assert!(decode(&bytes, DecodeOptions { threads, ..o.clone() }).data == one.data, "{threads:?}");
    }
}

/// The curve of a real Canon file: the radius the correction samples, against the camera's.
#[test]
fn canon_distortion_of_a_real_file() {
    let mut fixtures = common::fixtures::Fixtures::new("lens::canon_distortion_of_a_real_file");
    let Some(path) = fixtures.get("Canon/Canon EOS R50 V/IMG_0034.CR3") else { return };
    let raw = FlashRaw::open_path(path).unwrap();
    let found = raw.lens_corrections(&LensCorrectionOptions::default());
    assert_eq!(found.distortion.status, CorrectionStatus::Available);
    assert_eq!(found.vignetting.status, CorrectionStatus::UnvalidatedModel);
    assert_eq!(found.chromatic_aberration.status, CorrectionStatus::UnsupportedLayout);
    let [LensStep::Warp(warp)] = &found.model.steps[..] else { panic!("{:?}", found.model.steps) };
    // Measured on the camera's own JPEG: 2046 px from the centre the captured radius is
    // 0.9862 of the corrected one, 2877 px out 0.9769.
    for (captured, ratio) in [(2046.0, 0.9862), (2877.0, 0.9769)] {
        let corrected = captured / ratio;
        let source = warp.source(1, [warp.center[0] + corrected, warp.center[1]]);
        let got = (source[0] - warp.center[0]) / corrected;
        assert!((got - ratio).abs() < 0.001, "{corrected}: {got} {ratio}");
    }
}

/// A Canon file whose camera had the correction switched off still records the curves: the
/// camera policy leaves the geometry alone, the default corrects it.
#[test]
fn canon_correction_switched_off() {
    let mut fixtures = common::fixtures::Fixtures::new("lens::canon_correction_switched_off");
    let Some(path) = fixtures.get("Canon/Canon EOS R6 Mark III/IMG_4241.CR3") else { return };
    let raw = FlashRaw::open_path(path).unwrap();
    let found = raw.lens_corrections(&LensCorrectionOptions::default());
    assert_eq!(found.distortion.status, CorrectionStatus::Available);
    assert_eq!(found.distortion.camera_setting, Some(false));
    assert!(matches!(&found.model.steps[..], [LensStep::Warp(_)]), "{:?}", found.model.steps);
    for policy in [LensPolicy::Camera, LensPolicy::Off] {
        let found = raw.lens_corrections(&LensCorrectionOptions { policy, ..Default::default() });
        assert_eq!(found.distortion.status, CorrectionStatus::Available);
        assert!(found.model.steps.is_empty(), "{policy:?}: {:?}", found.model.steps);
    }
}

/// One real file per maker, pinned: the reference radius, the green radius ratio at half and
/// nine tenths of it, and red and blue against green there (pixels). The interpretations
/// these come from were checked against camera JPEGs and Adobe's conversions (see
/// `docs/research/lens-corrections.md`).
#[test]
fn maker_calibrations_of_real_files() {
    let mut fixtures = common::fixtures::Fixtures::new("lens::maker_calibrations_of_real_files");
    for (file, radius, half, outer, red, blue) in [
        ("SONY/DSC-RX100M7A/RX700064.ARW", 3288.263, 0.972412, 0.991455, 0.1791, 0.1653),
        ("Panasonic/DMC-ZS100/P1010048.RW2", 3288.0, 0.956985, 0.878699, 1.0743, 1.8893),
        ("Olympus/E-PL2/P9031909.ORF", 2520.0, 0.976754, 0.934623, 0.0, 0.0),
        ("Fujifilm/X-T3/AFXT2721.RAF", 3749.773, 0.988369, 0.951545, -3.92, 4.8148),
        ("Nikon/Z 6/DSC_0750.NEF", 3632.178, 0.94874, 0.974181, -0.7012, 0.9614),
    ] {
        let Some(path) = fixtures.get(file) else { continue };
        let raw = FlashRaw::open_path(path).unwrap();
        let found = raw.lens_corrections(&LensCorrectionOptions::default());
        let warp = found
            .model
            .steps
            .iter()
            .find_map(|s| match s {
                LensStep::Warp(w) => Some(w),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{file}: no warp, {found:?}"));
        assert!((warp.radius - radius).abs() < 0.01, "{file}: radius {}", warp.radius);
        // Source radius, in reference radii, of channel `c` at destination radius `r`.
        let at = |c: usize, r: f64| {
            (warp.source(c, [warp.center[0] + r * warp.radius, warp.center[1]])[0] - warp.center[0]) / warp.radius
        };
        for (r, want) in [(0.5, half), (0.9, outer)] {
            let got = at(1, r) / r;
            assert!((got - want).abs() < 1e-5, "{file}: green at {r}: {got}");
        }
        for (c, want) in [(0, red), (2, blue)] {
            let got = (at(c, 0.9) - at(1, 0.9)) * warp.radius;
            assert!((got - want).abs() < 1e-3, "{file}: channel {c}: {got}");
        }
    }
}

/// `off` is exactly the decode without lens options (the DNG's own vignetting opcode
/// included); `camera` and `on` agree where the file records no camera setting.
#[test]
fn lens_policies_on_a_file_without_camera_settings() {
    let bytes = file(&[warp([[1.0, 0.1, 0.0, 0.0]; 3]), vignette(0.3)]);
    let with = |policy| options(Some(LensCorrectionOptions { policy, ..bilinear() }));
    let plain = decode(&bytes, options(None));
    let off = decode(&bytes, with(LensPolicy::Off));
    assert!(off.lens_correction.is_none());
    assert_eq!(pixels(&off), pixels(&plain));
    assert_eq!(pixels(&decode(&bytes, with(LensPolicy::Camera))), pixels(&decode(&bytes, with(LensPolicy::On))));
    // Off is no setting at all, also for sensor data.
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let off = LensCorrectionOptions { policy: LensPolicy::Off, ..Default::default() };
    let sensor = DecodeOptions { lens_correction: Some(off), ..DecodeOptions::new(OutputFormat::RawU16) };
    raw.decode(sensor).unwrap();
}

fn with_flags(flags: u32, (id, body): (u32, Vec<u8>)) -> (u32, u32, Vec<u8>) {
    (id, flags, body)
}

fn list3(ops: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    dng_with(W, H, 2, &[0, 1, 1, 2], 0.0, &[list_tag(0xC74E, ops)])
}

fn states(f: &RawFrame) -> Vec<(u8, u32, OpcodeState)> {
    f.opcodes.iter().map(|o| (o.list, o.id, o.state)).collect()
}

fn difference(a: &RawFrame, b: &RawFrame) -> f32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    pixels(a).iter().zip(pixels(b)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// A required warp is part of the developed image whatever the lens options say; sensor
/// outputs and a decode without opcodes leave it to the caller.
#[test]
fn required_warps_are_part_of_the_developed_image() {
    let required = list3(&[with_flags(REQUIRED, zoom(0.9))]);
    let optional = list3(&[with_flags(OPTIONAL, zoom(0.9))]);
    // The default decode resamples like the default lens options.
    let lens = LensCorrectionOptions::default();
    let corrected = decode(&optional, options(Some(lens)));
    let flat = decode(&optional, options(None));
    let f = decode(&required, options(None));
    assert!(difference(&f, &corrected) < 2e-4);
    assert!(difference(&f, &flat) > 0.01);
    assert_eq!(states(&f), [(3, 1, OpcodeState::Applied)]);
    assert_eq!(states(&flat), [(3, 1, OpcodeState::Skipped)]);
    assert!(f.lens_correction.as_ref().unwrap().distortion);
    // Neither a policy nor a switched-off part nor a strength takes it away.
    for lens in [
        LensCorrectionOptions { policy: LensPolicy::Off, ..lens },
        LensCorrectionOptions { distortion: false, ..lens },
        LensCorrectionOptions { distortion_strength: 0.25, ..lens },
    ] {
        let g = decode(&required, options(Some(lens)));
        assert!(difference(&g, &f) < 2e-4, "{lens:?}");
    }
    // The bypass.
    let bypass = decode(&required, DecodeOptions { apply_opcodes: false, ..options(None) });
    assert!(difference(&bypass, &flat) < 1e-6);
    assert_eq!(states(&bypass), [(3, 1, OpcodeState::Pending)]);
    // ... after which the lens options govern it like any other.
    let asked = decode(&required, DecodeOptions { apply_opcodes: false, ..options(Some(lens)) });
    assert!(difference(&asked, &corrected) < 2e-4);
    // Sensor outputs hold the samples as stored.
    let raw = FlashRaw::open(required.as_slice()).unwrap();
    for output in [OutputFormat::RawU16, OutputFormat::NormalizedF32] {
        let g = raw.decode(DecodeOptions::new(output)).unwrap();
        assert_eq!(states(&g), [(3, 1, OpcodeState::Pending)], "{output:?}");
    }
    assert_eq!(raw.opcodes()[0].state, OpcodeState::Applied);
    // A region is cut from the corrected image.
    let region = Rect::new(8, 6, 32, 20);
    let r = raw.decode(DecodeOptions { region: Some(region), ..options(None) }).unwrap();
    assert_eq!((r.width, r.height), (32, 20));
    let at = ((region.y * W + region.x) * 3) as usize;
    assert!((pixels(&r)[0] - pixels(&f)[at]).abs() < 1e-6);
    // The finished photo takes the file's orientation after the warp; half size too.
    let half = raw.decode(DecodeOptions { demosaic: Demosaic::HalfSize, ..options(None) }).unwrap();
    assert_eq!((half.width, half.height), (W / 2, H / 2));
    assert_eq!(states(&half), [(3, 1, OpcodeState::Applied)]);
}

/// An identity warp that the file requires leaves the decode as it is.
#[test]
fn required_identity_warps_change_nothing() {
    let bytes = list3(&[with_flags(REQUIRED, zoom(1.0))]);
    let f = decode(&bytes, options(None));
    assert!(f.lens_correction.is_none());
    assert_eq!(states(&f), [(3, 1, OpcodeState::Applied)]);
    assert_eq!(pixels(&f), pixels(&decode(&list3(&[]), options(None))));
}

/// A sensor output leaves list 1 to the caller; the other stages apply it.
#[test]
fn sensor_outputs_hold_the_samples_as_stored() {
    let mut table: Vec<u8> = [0, 0, H, W, 0, 1, 1, 1].iter().flat_map(|v: &u32| v.to_be_bytes()).collect();
    table.extend(65536u32.to_be_bytes());
    table.extend((0..65536u32).flat_map(|i| ((i / 2) as u16).to_be_bytes()));
    let with = dng_with(W, H, 2, &[0, 1, 1, 2], 0.0, &[list_tag(0xC740, &[(7, REQUIRED, table)])]);
    let plain = dng_with(W, H, 2, &[0, 1, 1, 2], 0.0, &[]);
    let raw_of = |bytes: &[u8]| decode(bytes, DecodeOptions::new(OutputFormat::RawU16));
    assert!(raw_of(&with).data == raw_of(&plain).data);
    assert_eq!(states(&raw_of(&with)), [(1, 7, OpcodeState::Pending)]);
    let normalized = |bytes: &[u8]| decode(bytes, DecodeOptions::new(OutputFormat::NormalizedF32));
    assert!(normalized(&with).data != normalized(&plain).data);
    assert_eq!(states(&normalized(&with)), [(1, 7, OpcodeState::Applied)]);
}

/// What cannot be applied fails the decode when the file requires it, and is reported when
/// it does not. Sensor data and the bypass never fail.
#[test]
fn unsupported_opcodes() {
    let unknown = |flags| list3(&[(999, flags, vec![0; 8])]);
    let required = unknown(REQUIRED);
    let raw = FlashRaw::open(required.as_slice()).unwrap();
    let e = raw.decode(options(None)).unwrap_err();
    assert!(matches!(&e, Error::NotAvailable(m) if m.contains("Opcode999")), "{e}");
    // The file can still be described.
    let listed = raw.opcodes();
    assert_eq!((listed.len(), listed[0].id, listed[0].state), (1, 999, OpcodeState::Pending));
    assert!(!listed[0].reason.is_empty());
    raw.decode(DecodeOptions { apply_opcodes: false, ..options(None) }).unwrap();
    raw.decode(DecodeOptions::new(OutputFormat::RawU16)).unwrap();
    let skipped = decode(&unknown(OPTIONAL), options(None));
    assert_eq!(states(&skipped), [(3, 999, OpcodeState::Skipped)]);
    // A required warp that cannot be read.
    let damaged = list3(&[(1, REQUIRED, vec![0, 0, 0, 1])]);
    let e = FlashRaw::open(damaged.as_slice()).unwrap().decode(options(None)).unwrap_err();
    assert!(matches!(e, Error::NotAvailable(_)), "{e}");
}

/// Opcodes marked as skippable for previews are left out of half-size decodes only.
#[test]
fn preview_skippable_opcodes() {
    let bytes = list3(&[with_flags(PREVIEW_SKIPPABLE, vignette(0.5))]);
    assert_eq!(states(&decode(&bytes, options(None))), [(3, 3, OpcodeState::Applied)]);
    let half = decode(&bytes, DecodeOptions { demosaic: Demosaic::HalfSize, ..options(None) });
    assert_eq!(states(&half), [(3, 3, OpcodeState::Skipped)]);
    let required = list3(&[with_flags(REQUIRED, vignette(0.5))]);
    let half = decode(&required, DecodeOptions { demosaic: Demosaic::HalfSize, ..options(None) });
    assert_eq!(states(&half), [(3, 3, OpcodeState::Applied)]);
    let flat = decode(&list3(&[]), DecodeOptions { demosaic: Demosaic::HalfSize, ..options(None) });
    assert!(difference(&half, &flat) > 0.01);
}

/// An opcode listed after a warp works on the corrected image: a gain map that darkens the
/// left half darkens the left half of the result, whatever the warp moved there. The
/// streamed pass and the whole-image one agree.
#[test]
fn opcodes_after_a_warp_work_on_the_corrected_image() {
    const TALL: u32 = 700;
    // ScalePerColumn: columns below W / 2 halved.
    let mut body: Vec<u8> = [0, 0, TALL, W / 2, 0, 3, 1, 1].iter().flat_map(|v: &u32| v.to_be_bytes()).collect();
    body.extend((W / 2).to_be_bytes());
    body.extend((0..W / 2).flat_map(|_| 0.5f32.to_bits().to_be_bytes()));
    let make = |ops: &[(u32, u32, Vec<u8>)]| dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[list_tag(0xC74E, ops)]);
    let warp = with_flags(REQUIRED, zoom(0.8));
    let scaled = make(&[warp.clone(), (13, REQUIRED, body.clone())]);
    let plain = make(std::slice::from_ref(&warp));
    let (a, b) = (decode(&scaled, options(None)), decode(&plain, options(None)));
    for y in [0, TALL / 2, TALL - 1] {
        for x in [0, W / 2 - 1, W / 2, W - 1] {
            let at = ((y * W + x) * 3) as usize;
            let factor = if x < W / 2 { 0.5 } else { 1.0 };
            assert!((pixels(&a)[at] - factor * pixels(&b)[at]).abs() < 1e-5, "{x},{y}");
        }
    }
    // Listed before the warp, the edge of the darkened half moves with it.
    let before = decode(&make(&[(13, REQUIRED, body.clone()), warp.clone()]), options(None));
    assert!(difference(&before, &a) > 0.01);
    // An opcode before the warp keeps the correction on the whole-image path: same pixels.
    let (id, noop) = no_op_pixel_opcode(W, TALL);
    let whole = decode(&make(&[(id, REQUIRED, noop), warp, (13, REQUIRED, body)]), options(None));
    assert!(difference(&whole, &a) < 5e-6);
}

/// Row-wise opcodes ahead of the warp run with the develop of the camera image; the result is the
/// whole-image one, and a gain listed before them keeps the whole-image order.
#[test]
fn opcodes_before_a_warp_stream() {
    const TALL: u32 = 700;
    let mut body: Vec<u8> = [0, 0, TALL, W / 2, 0, 3, 1, 1].iter().flat_map(|v: &u32| v.to_be_bytes()).collect();
    body.extend((W / 2).to_be_bytes());
    body.extend((0..W / 2).flat_map(|_| 0.5f32.to_bits().to_be_bytes()));
    let make = |ops: &[(u32, u32, Vec<u8>)]| dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[list_tag(0xC74E, ops)]);
    let warp = with_flags(REQUIRED, zoom(0.8));
    let (id, noop) = no_op_pixel_opcode(W, TALL);
    for orientation in [1u16, 6] {
        let tag = (0x0112, 3u16, 1u32, orientation.to_le_bytes().to_vec());
        let with_tag = |ops: &[(u32, u32, Vec<u8>)]| {
            dng_with(W, TALL, 2, &[0, 1, 1, 2], 3.0, &[tag.clone(), list_tag(0xC74E, ops)])
        };
        let o = DecodeOptions { demosaic: Demosaic::Ahd, output: OutputFormat::LinearRgbF32, ..options(None) };
        let streamed = decode(&with_tag(&[(13, REQUIRED, body.clone()), warp.clone()]), o.clone());
        let whole = decode(&with_tag(&[(id, REQUIRED, noop.clone()), (13, REQUIRED, body.clone()), warp.clone()]), o);
        assert!(difference(&streamed, &whole) < 5e-6, "{orientation}");
    }
    // The darkened half of the frame is darkened before the warp moves it.
    let before = decode(&make(&[(13, REQUIRED, body.clone()), warp.clone()]), options(None));
    let after = decode(&make(&[warp, (13, REQUIRED, body)]), options(None));
    assert!(difference(&before, &after) > 0.01);
}
