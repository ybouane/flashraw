//! Limits on a decode's result and memory (the sensor limits are tested with the decoders).

use flashraw::{DecodeOptions, Demosaic, Error, FlashRaw, Limits, OutputFormat, Rect};

mod common;
use common::synthetic::dng_with;

fn run(raw: &FlashRaw<'_>, output: OutputFormat, limits: Limits, demosaic: Demosaic) -> Result<(), Error> {
    raw.decode(DecodeOptions { limits, demosaic, ..DecodeOptions::new(output) }).map(|_| ())
}

#[test]
fn output_pixels_are_bounded_apart_from_sensor_samples() {
    let bytes = dng_with(192, 128, 2, &[0, 1, 1, 2], 0.0, &[]);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    // The sensor holds 24,576 samples: its developed image has three or four times as many,
    // which `max_samples` does not count.
    let sensor_sized = Limits::default().with_max_samples(24_576);
    run(&raw, OutputFormat::Rgba8, sensor_sized, Demosaic::Auto).unwrap();
    let small = sensor_sized.with_max_output_pixels(10_000);
    let refused = run(&raw, OutputFormat::Rgba8, small, Demosaic::Auto);
    assert!(matches!(refused, Err(Error::LimitExceeded(_))), "{refused:?}");
    // Half size and a region fit.
    run(&raw, OutputFormat::Rgba8, small, Demosaic::HalfSize).unwrap();
    let region = DecodeOptions { limits: small, ..DecodeOptions::new(OutputFormat::Rgb16) };
    raw.decode_region(Rect::new(0, 0, 100, 100), region).unwrap();
}

#[test]
fn memory_limit_is_checked_against_the_estimate() {
    let bytes = dng_with(192, 128, 2, &[0, 1, 1, 2], 0.0, &[]);
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let plain = DecodeOptions::new(OutputFormat::Rgba8);
    let need = raw.estimated_memory(&plain);
    let denoised = DecodeOptions { luma_noise_reduction: 0.5, ..plain.clone() };
    assert!(raw.estimated_memory(&denoised) > need);
    assert!(raw.estimated_memory(&DecodeOptions::new(OutputFormat::RawU16)) < need);
    let limits = Limits::default().with_max_memory(need);
    raw.decode(DecodeOptions { limits, ..plain.clone() }).unwrap();
    let refused = raw.decode(DecodeOptions { limits, ..denoised });
    assert!(matches!(refused, Err(Error::LimitExceeded(_))), "{:?}", refused.map(|_| ()));
}
