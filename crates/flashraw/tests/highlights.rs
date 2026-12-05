//! Highlight handling: judged on the values as measured (before white balance), whatever the
//! demosaic; `Auto`, the default, is plain clipping.

use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, Highlights, OutputFormat, Tone};

mod common;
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
