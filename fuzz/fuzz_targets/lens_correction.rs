//! Lens calibration of arbitrary files: the makers' records and DNG warps are interpreted,
//! the operations built and a corrected decode run, without panics. Damaged calibration
//! must never stop a file that decodes without it.
#![no_main]
use flashraw::lens::{LensCorrectionOptions, LensCrop, Resampling};
use flashraw::{DecodeOptions, Demosaic, FlashRaw, Limits, OutputFormat};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = Limits::default().with_max_samples(4 << 20).with_max_dimension(8192);
    let Ok(raw) = FlashRaw::open_with(data, limits) else { return };
    let pick = data.last().copied().unwrap_or(0);
    let lens = LensCorrectionOptions {
        allow_experimental: true,
        crop: [LensCrop::PreserveCanvas, LensCrop::AutoCrop, LensCrop::ExpandCanvas][usize::from(pick % 3)],
        resampling: [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3][usize::from(pick / 3 % 3)],
        ..Default::default()
    };
    let _ = raw.lens_corrections(&lens);
    let _ = raw.lens_sampling_grid(&lens, 32);
    let options = |lens_correction| DecodeOptions {
        limits,
        threads: Some(1),
        lens_correction,
        demosaic: Demosaic::HalfSize,
        ..DecodeOptions::new(OutputFormat::LinearRgbF32)
    };
    if raw.decode(options(None)).is_ok() {
        if let Err(e) = raw.decode(options(Some(lens))) {
            // An expanded canvas of a hostile model may exceed the limits; nothing else may fail.
            assert_eq!(e.kind(), "LimitExceeded", "{e}");
        }
    }
});
