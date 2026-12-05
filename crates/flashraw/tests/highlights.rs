//! Highlight handling: judged on the values as measured (before white balance), whatever the
//! demosaic; `Auto`, the default, is plain clipping.

use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, Highlights, OutputFormat, RawFrame, Tone};

mod common;
use common::fixtures::Fixtures;
use common::synthetic::dng_with;

/// The synthetic frame with `AsShotNeutral` red `1 / red_gain` and white level `white` (its
/// samples run from about 12000 to 34000).
fn scene(red_gain: u32, white: u32) -> Vec<u8> {
    let neutral = [(1u32, red_gain), (1, 1), (2, 3)];
    let neutral = neutral.iter().flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()].concat()).collect();
    let mut bytes = dng_with(192, 128, 2, &[0, 1, 1, 2], 0.0, &[(50728, 5, 3, neutral)]);
    // Patch the value of the WhiteLevel entry (tag 0xC61D, LONG, one value).
    let entry = [0x1D, 0xC6, 4, 0, 1, 0, 0, 0];
    let at = bytes.windows(8).position(|w| w == entry).expect("WhiteLevel entry") + 8;
    bytes[at..at + 4].copy_from_slice(&white.to_le_bytes());
    bytes
}

const DEMOSAICS: [Demosaic; 6] =
    [Demosaic::Bilinear, Demosaic::HalfSize, Demosaic::Ahd, Demosaic::EdgeAware, Demosaic::Ppg, Demosaic::Rcd];

fn decode(raw: &FlashRaw<'_>, demosaic: Demosaic, highlights: Highlights) -> Vec<u16> {
    let o = DecodeOptions {
        demosaic,
        highlights,
        tone: Tone::Linear,
        backend: Backend::Cpu,
        ..DecodeOptions::new(OutputFormat::Rgb16)
    };
    raw.decode(o).unwrap().as_u16().unwrap().to_vec()
}

#[test]
fn colours_below_saturation_are_left_alone_by_every_demosaic() {
    // The brightest sample is about half of white, while the balanced red is well above it.
    let bytes = scene(3, 65535);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    for d in DEMOSAICS {
        let clip = decode(&raw, d, Highlights::Clip);
        assert!(clip == decode(&raw, d, Highlights::Neutral), "{d:?}: neutral changed unclipped pixels");
        assert!(clip == decode(&raw, d, Highlights::Auto), "{d:?}");
    }
}

#[test]
fn saturated_pixels_fade_to_neutral() {
    // Every sample is at or above the white level.
    let bytes = scene(2, 11000);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let tint = |p: &[u16]| p.chunks_exact(3).map(|c| c.iter().max().unwrap() - c.iter().min().unwrap()).max().unwrap();
    for d in DEMOSAICS {
        let neutral = decode(&raw, d, Highlights::Neutral);
        assert!(tint(&neutral) < 700, "{d:?}: neutral leaves a tint of {}", tint(&neutral));
        assert!(decode(&raw, d, Highlights::Auto) == decode(&raw, d, Highlights::Clip), "{d:?}");
    }
}

#[test]
fn linear_outputs_take_the_same_modes() {
    let bytes = scene(3, 30000);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    let linear = |highlights| {
        let o = DecodeOptions { highlights, ..DecodeOptions::new(OutputFormat::LinearRgbF32) };
        raw.decode(o).unwrap().as_f32().unwrap().to_vec()
    };
    assert!(linear(Highlights::Auto) == linear(Highlights::Clip));
    assert!(linear(Highlights::Auto) != linear(Highlights::Neutral));
}

#[test]
fn reconstruction_of_a_clipped_neutral_stays_neutral() {
    // Every sample is at or above the white level: no channel has anything to rebuild from.
    let bytes = scene(2, 11000);
    let raw = FlashRaw::open(&bytes[..]).unwrap();
    for d in DEMOSAICS {
        assert!(decode(&raw, d, Highlights::Reconstruct) == decode(&raw, d, Highlights::Neutral), "{d:?}");
    }
}

/// A photograph that is not part of the regression corpus: under `$FLASHRAW_REALWORLD` (or the
/// corpus directory), at the first of `places` that exists.
fn real_photo(fixtures: &mut Fixtures, places: [&str; 2]) -> Option<std::path::PathBuf> {
    let root =
        std::env::var_os("FLASHRAW_REALWORLD").map_or_else(|| fixtures.root().to_path_buf(), std::path::PathBuf::from);
    let place = places.iter().find(|p| root.join(p).exists()).unwrap_or(&places[0]);
    fixtures.check(places[0], root.join(place))
}

/// The default development of a photograph with each highlight mode, as `(clip, reconstruct)`.
fn photo(path: &std::path::Path) -> (RawFrame, RawFrame) {
    let raw = FlashRaw::open_path(path).unwrap();
    let decode = |highlights| {
        let o = DecodeOptions { highlights, backend: Backend::Cpu, ..DecodeOptions::new(OutputFormat::Rgb16) };
        raw.decode(o).unwrap()
    };
    (decode(Highlights::Clip), decode(Highlights::Reconstruct))
}

/// The pixels of a rectangle, as fractions of full scale.
fn pixels(frame: &RawFrame, x: usize, y: usize, w: usize, h: usize) -> Vec<[f32; 3]> {
    let data = frame.as_u16().unwrap();
    let width = frame.width() as usize;
    (y..y + h)
        .flat_map(|row| data[(row * width + x) * 3..(row * width + x + w) * 3].chunks_exact(3))
        .map(|p| std::array::from_fn(|k| f32::from(p[k]) / 65535.0))
        .collect()
}

/// Between the 10th and the 95th percentile of channel `k`.
fn spread(p: &[[f32; 3]], k: usize) -> f32 {
    let mut v: Vec<f32> = p.iter().map(|p| p[k]).collect();
    v.sort_by(f32::total_cmp);
    v[v.len() * 95 / 100] - v[v.len() / 10]
}

fn median(p: &[[f32; 3]], k: usize) -> f32 {
    let mut v: Vec<f32> = p.iter().map(|p| p[k]).collect();
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// An orange billboard in Times Square with white lettering: red and green clip on the sign,
/// so plain clipping leaves it yellow with the lettering only visible in blue.
#[test]
fn reconstruct_recovers_a_clipped_billboard() {
    let mut fixtures = Fixtures::new("highlights::reconstruct_recovers_a_clipped_billboard");
    let places = [
        "Huawei/1125_20160317_211136_148_payload_N000.dng",
        "datasets/hdrplus/1125_20160317_211136_148_payload_N000.dng",
    ];
    let Some(path) = real_photo(&mut fixtures, places) else { return };
    let (clip, rebuilt) = photo(&path);
    let text = |f| pixels(f, 1800, 1040, 160, 130);
    assert!(spread(&text(&clip), 1) < 0.02, "clip: {}", spread(&text(&clip), 1));
    assert!(spread(&text(&rebuilt), 1) > 0.08, "lettering: {}", spread(&text(&rebuilt), 1));
    let background = pixels(&rebuilt, 1775, 1180, 55, 80);
    let [r, g, b] = std::array::from_fn(|k| median(&background, k));
    assert!(r - g > 0.05 && g - b > 0.15, "the sign is orange: {r} {g} {b}");
}

/// A tower floodlit in blue: the blue channel clips over much of it, and the lamps below
/// saturate green first. The tower must stay blue and the lamps must not turn pink.
#[test]
fn reconstruct_keeps_saturated_blue_and_white_lamps() {
    let mut fixtures = Fixtures::new("highlights::reconstruct_keeps_saturated_blue_and_white_lamps");
    let Some(path) = real_photo(&mut fixtures, ["Apple/IMG_3847.DNG", "pixls/27551/IMG_3847.DNG"]) else { return };
    let (clip, rebuilt) = photo(&path);

    let tower = |f| pixels(f, 1320, 2200, 180, 400);
    let (before, after) = (tower(&clip), tower(&rebuilt));
    let blue: Vec<[f32; 3]> = before.iter().zip(&after).filter(|(c, _)| c[2] > 0.99).map(|(_, r)| *r).collect();
    assert!(blue.len() > 10_000, "{}", blue.len());
    let mean: [f32; 3] = std::array::from_fn(|k| blue.iter().map(|p| p[k]).sum::<f32>() / blue.len() as f32);
    assert!(mean[2] > 0.99 && mean[0] < 0.5 && mean[1] < 0.45, "the tower is blue: {mean:?}");

    let whole = |f: &RawFrame| pixels(f, 0, 0, f.width() as usize, f.height() as usize);
    let (before, after) = (whole(&clip), whole(&rebuilt));
    let white: Vec<[f32; 3]> =
        before.iter().zip(&after).filter(|(c, _)| c.iter().all(|v| *v > 0.95)).map(|(_, r)| *r).collect();
    let pink = white.iter().filter(|p| p[0] - p[1] > 0.08 && p[2] - p[1] > 0.08).count();
    assert!(pink * 100 < white.len(), "{pink} of {} white pixels turned pink", white.len());
}
