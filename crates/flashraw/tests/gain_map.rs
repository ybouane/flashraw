//! DNG gain table maps (`ProfileGainTableMap`, `ProfileGainTableMap2`): `Tone::Standard`
//! applies them by position, before the tone curve (the file's `ProfileToneCurve` when it has
//! one), and the linear tone and linear outputs leave them alone.

use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, OutputFormat, Rect, Tone};

mod common;
use common::synthetic::{dng, dng_with};

const BAYER: [u8; 4] = [0, 1, 1, 2];
const W: u32 = 192;
const H: u32 = 128;
const PGTM: u16 = 0xCD2D;
const PGTM2: u16 = 0xCD40;

type Tag = (u16, u16, u32, Vec<u8>);

/// A little-endian gain table map of `tables[v][h]` constant tables: spacing so that each table
/// sits at the centre of its share of the image.
fn map(tag: u16, tables: &[&[f32]]) -> Tag {
    let (v, h, n) = (tables.len() as u32, tables[0].len() as u32, 2u32);
    let mut b = Vec::new();
    b.extend(v.to_le_bytes());
    b.extend(h.to_le_bytes());
    for x in [1.0 / v as f64, 1.0 / h as f64, 0.5 / v as f64, 0.5 / h as f64] {
        b.extend(x.to_le_bytes());
    }
    b.extend(n.to_le_bytes());
    for w in [1.0f32 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0] {
        b.extend(w.to_le_bytes());
    }
    if tag == PGTM2 {
        b.extend(3u32.to_le_bytes()); // 32-bit float gains
        for x in [1.0f32, 0.0, 1.0] {
            b.extend(x.to_le_bytes());
        }
    }
    for row in tables {
        for &g in *row {
            for _ in 0..n {
                b.extend(g.to_le_bytes());
            }
        }
    }
    (tag, 7, b.len() as u32, b)
}

fn file(tags: &[Tag]) -> Vec<u8> {
    dng_with(W, H, 2, &BAYER, 1.0, tags)
}

fn opts() -> DecodeOptions {
    DecodeOptions {
        output: OutputFormat::Rgb16,
        demosaic: Demosaic::Bilinear,
        backend: Backend::Cpu,
        ..DecodeOptions::new(OutputFormat::Rgb16)
    }
}

fn decode(bytes: &[u8], o: DecodeOptions) -> Vec<u16> {
    FlashRaw::open(bytes).unwrap().decode(o).unwrap().as_u16().unwrap().to_vec()
}

fn worst(a: &[u16], b: &[u16]) -> u16 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap()
}

/// Mean of the columns `x0..x1`.
fn mean_columns(v: &[u16], w: usize, x0: usize, x1: usize) -> f64 {
    let s: u64 = v.chunks_exact(w * 3).flat_map(|r| &r[x0 * 3..x1 * 3]).map(|&x| x as u64).sum();
    s as f64 / (v.len() / (w * 3) * (x1 - x0) * 3) as f64
}

#[test]
fn the_metadata_carries_the_map_and_version_2_wins() {
    let bytes = file(&[map(PGTM, &[&[1.5, 1.5]]), map(PGTM2, &[&[2.0], &[3.0]])]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let d = raw.metadata().dng.as_ref().unwrap();
    assert_eq!(d.gain_table_map_dims, Some([2, 1, 2, 2]));
    assert_eq!(d.gain_table_map.as_ref().unwrap().gains[..], [2.0, 2.0, 3.0, 3.0]);
    let only = file(&[map(PGTM, &[&[1.5, 1.5]])]);
    let raw = FlashRaw::open(&only[..]).unwrap();
    assert_eq!(raw.metadata().dng.as_ref().unwrap().gain_table_map_dims, Some([1, 2, 2, 1]));
    // A map that does not fit its tag is skipped.
    let mut broken = map(PGTM, &[&[1.5, 1.5]]);
    broken.3.truncate(70);
    broken.2 = 70;
    let bytes = file(&[broken]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    assert_eq!(raw.metadata().dng.as_ref().unwrap().gain_table_map_dims, None);
}

#[test]
fn a_uniform_gain_is_exposure_before_the_curve() {
    let plain = dng(W, H, 2, &BAYER, 1.0);
    let doubled = file(&[map(PGTM, &[&[2.0]])]);
    let with_map = decode(&doubled, opts());
    let exposed = decode(&plain, DecodeOptions { exposure: 1.0, ..opts() });
    assert!(worst(&with_map, &exposed) <= 3, "{}", worst(&with_map, &exposed));
    assert!(worst(&with_map, &decode(&plain, opts())) > 2000);
    // The caller's exposure adds to it.
    let more = decode(&doubled, DecodeOptions { exposure: -1.0, ..opts() });
    assert!(worst(&more, &decode(&plain, opts())) <= 3);
    // The other outputs ignore the map.
    for o in
        [DecodeOptions { tone: Tone::Linear, ..opts() }, DecodeOptions { output: OutputFormat::LinearRgb16, ..opts() }]
    {
        assert_eq!(decode(&doubled, o.clone()), decode(&plain, o));
    }
    let raw = |bytes: &[u8]| {
        FlashRaw::open(bytes)
            .unwrap()
            .decode(DecodeOptions::new(OutputFormat::RawU16))
            .unwrap()
            .as_u16()
            .unwrap()
            .to_vec()
    };
    assert_eq!(raw(&doubled), raw(&plain));
}

#[test]
fn the_tables_apply_by_position() {
    let plain = dng(W, H, 2, &BAYER, 1.0);
    // Left half of the image halved, right half doubled.
    let bytes = file(&[map(PGTM, &[&[0.5, 2.0]])]);
    let (a, b) = (decode(&plain, opts()), decode(&bytes, opts()));
    let w = W as usize;
    assert!(mean_columns(&b, w, 0, 40) < 0.8 * mean_columns(&a, w, 0, 40));
    // The curve compresses what the gain lifts near white.
    assert!(mean_columns(&b, w, 150, w) > 1.08 * mean_columns(&a, w, 150, w));
    // Threads change nothing; a region is the same pixels as the whole frame.
    assert_eq!(b, decode(&bytes, DecodeOptions { threads: Some(1), ..opts() }));
    let r = Rect { x: 64, y: 32, width: 80, height: 48 };
    let part = decode(&bytes, DecodeOptions { region: Some(r), ..opts() });
    let cut: Vec<u16> = (r.y..r.y + r.height)
        .flat_map(|y| {
            let at = (y as usize * w + r.x as usize) * 3;
            b[at..at + r.width as usize * 3].to_vec()
        })
        .collect();
    // The demosaic reflects at a region's own edges: compare its interior.
    let rw = r.width as usize * 3;
    for row in 2..r.height as usize - 2 {
        assert_eq!(part[row * rw + 6..(row + 1) * rw - 6], cut[row * rw + 6..(row + 1) * rw - 6], "row {row}");
    }
    // Half size keeps the positions.
    let half = decode(&bytes, DecodeOptions { demosaic: Demosaic::HalfSize, ..opts() });
    let half_plain = decode(&plain, DecodeOptions { demosaic: Demosaic::HalfSize, ..opts() });
    assert!(mean_columns(&half, w / 2, 0, 20) < 0.8 * mean_columns(&half_plain, w / 2, 0, 20));
    assert!(mean_columns(&half, w / 2, 75, w / 2) > 1.08 * mean_columns(&half_plain, w / 2, 75, w / 2));
}

#[test]
fn a_map_brings_the_files_own_tone_curve() {
    // An identity ProfileToneCurve with a gain of 1 and no baseline exposure is a linear tone.
    let curve: Vec<u8> = [0.0f32, 0.0, 0.5, 0.5, 1.0, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let curve_tag: Tag = (0xC6FC, 11, 6, curve);
    let with_both = file(&[map(PGTM, &[&[1.0]]), curve_tag.clone()]);
    let linear = decode(&with_both, DecodeOptions { tone: Tone::Linear, ..opts() });
    assert!(worst(&decode(&with_both, opts()), &linear) <= 3);
    // Without the map the standard curve applies, whatever the profile says.
    let curve_only = file(&[curve_tag]);
    assert_eq!(decode(&curve_only, opts()), decode(&dng(W, H, 2, &BAYER, 1.0), opts()));
}

#[test]
fn noise_reduction_and_orientation_work_with_a_map() {
    let bytes = file(&[map(PGTM, &[&[0.5, 2.0]]), (0x0112, 3, 1, 6u16.to_le_bytes().to_vec())]);
    let o = DecodeOptions { luma_noise_reduction: 0.5, chroma_noise_reduction: 0.5, ..opts() };
    let f = FlashRaw::open(&bytes[..]).unwrap().decode(o).unwrap();
    assert_eq!((f.width(), f.height()), (H, W));
    // Rotated by 90 degrees clockwise: the left (darkened) half is now on top.
    let v = f.as_u16().unwrap();
    let rows = |a: usize, b: usize| {
        v[a * H as usize * 3..b * H as usize * 3].iter().map(|&x| x as f64).sum::<f64>()
            / ((b - a) * H as usize * 3) as f64
    };
    assert!(rows(0, 40) < rows(150, 190) * 0.7);
}

/// Linear float options with the map applied.
fn linear(output: OutputFormat) -> DecodeOptions {
    DecodeOptions { output, apply_gain_table_map: true, ..opts() }
}

fn floats(bytes: &[u8], o: DecodeOptions) -> Vec<f32> {
    let frame = FlashRaw::open(bytes).unwrap().decode(o).unwrap();
    match frame.output {
        OutputFormat::LinearRgbF16 => frame.as_f16_bits().unwrap().iter().map(|&b| f16_value(b)).collect(),
        _ => frame.as_f32().unwrap().to_vec(),
    }
}

/// The value of a finite half float.
fn f16_value(b: u16) -> f32 {
    let (exp, frac) = (i32::from(b >> 10 & 31), f32::from(b & 1023));
    let v = if exp == 0 { frac * 2f32.powi(-24) } else { (1.0 + frac / 1024.0) * 2f32.powi(exp - 15) };
    if b >> 15 == 1 { -v } else { v }
}

fn off_by(a: &[f32], b: &[f32], scale: f32) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y * scale).abs()).fold(0.0, f32::max)
}

#[test]
fn linear_outputs_apply_the_map_on_request() {
    let plain = dng(W, H, 2, &BAYER, 1.0);
    let doubled = file(&[map(PGTM, &[&[2.0]])]);
    for output in [OutputFormat::LinearRgbF32, OutputFormat::LinearRgbF16] {
        let without = floats(&plain, linear(output));
        // Off by default.
        assert_eq!(floats(&doubled, DecodeOptions { output, ..opts() }), without);
        // A file without a map is unchanged.
        assert_eq!(floats(&plain, DecodeOptions { output, ..opts() }), without);
        let with = floats(&doubled, linear(output));
        assert!(off_by(&with, &without, 2.0) < 2e-3, "{output:?}: {}", off_by(&with, &without, 2.0));
        // Exposure comes after the gain, and noise reduction (a separate float pass) keeps it.
        let less = floats(&doubled, DecodeOptions { exposure: -1.0, ..linear(output) });
        assert!(off_by(&less, &without, 1.0) < 2e-3);
        let denoised = DecodeOptions { chroma_noise_reduction: 0.5, luma_noise_reduction: 0.5, ..linear(output) };
        let off = off_by(&floats(&doubled, denoised.clone()), &floats(&plain, denoised), 2.0);
        assert!(off < 2e-3, "{output:?} with noise reduction: {off}");
    }
    // The option means nothing for display and raw outputs: asking is an error.
    let raw = FlashRaw::open(&doubled[..]).unwrap();
    for o in [opts(), DecodeOptions::new(OutputFormat::RawU16)] {
        let e = raw.decode(DecodeOptions { apply_gain_table_map: true, ..o }).unwrap_err();
        assert!(e.to_string().contains("apply_gain_table_map"), "{e}");
    }
    // The integer linear output would clip.
    let e = raw.decode(linear(OutputFormat::LinearRgb16)).unwrap_err();
    assert_eq!(e.kind(), "InvalidArgument", "{e}");
}

#[test]
fn linear_gains_follow_position_and_region() {
    let plain = dng(W, H, 2, &BAYER, 1.0);
    let bytes = file(&[map(PGTM, &[&[0.5, 2.0]])]);
    let o = linear(OutputFormat::LinearRgbF32);
    let (a, b) = (floats(&plain, o.clone()), floats(&bytes, o.clone()));
    let w = W as usize;
    // The tables sit at a quarter and three quarters of the width, constant beyond them.
    for (x, gain) in [(4, 0.5), (W as usize / 2, 1.25), (w - 5, 2.0)] {
        let at = (40 * w + x) * 3;
        assert!((b[at] - a[at] * gain).abs() < 0.02 * a[at] + 1e-4, "column {x}: {} vs {} x {gain}", b[at], a[at]);
    }
    assert_eq!(b, floats(&bytes, DecodeOptions { threads: Some(1), ..o.clone() }));
    let r = Rect { x: 64, y: 32, width: 80, height: 48 };
    let part = floats(&bytes, DecodeOptions { region: Some(r), ..o });
    let at = ((r.y + 20) as usize * w + (r.x + 20) as usize) * 3;
    let inside = (20 * r.width as usize + 20) * 3;
    assert!((part[inside] - b[at]).abs() < 1e-4);
}

/// What the documentation tells an application to do: the linear output with the map, then the
/// baseline exposure, then the tone curve, is the standard render. An identity curve leaves only
/// the encoding.
#[test]
fn the_linear_output_with_the_map_reproduces_the_standard_render() {
    let float4 = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let baseline = (50730u16, 10u16, 1u32, [(-3i32).to_le_bytes(), 4i32.to_le_bytes()].concat());
    let identity = (50940u16, 11u16, 4u32, float4(&[0.0, 0.0, 1.0, 1.0]));
    let bytes = file(&[baseline, identity, map(PGTM, &[&[0.5, 1.8], &[1.4, 0.7]])]);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let d = raw.metadata().dng.as_ref().unwrap();
    assert_eq!(d.baseline_exposure, Some(-0.75));
    assert_eq!(d.camera_profile.as_ref().unwrap().tone_curve.as_ref().unwrap().len(), 2);
    let shown = decode(&bytes, opts());
    let k = 2f32.powf(-0.75);
    let srgb = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        let s = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (s * 65535.0 + 0.5) as u16
    };
    let linear = floats(&bytes, linear(OutputFormat::LinearRgbF32));
    // Away from white, where the standard tone treats the channels together.
    let mut checked = 0;
    for (p, q) in linear.chunks_exact(3).zip(shown.chunks_exact(3)) {
        if p.iter().all(|&v| v * k < 0.95) {
            for c in 0..3 {
                assert!(srgb(p[c] * k).abs_diff(q[c]) <= 40, "{} {}", srgb(p[c] * k), q[c]);
            }
            checked += 1;
        }
    }
    assert!(checked > linear.len() / 6, "{checked}");
}
