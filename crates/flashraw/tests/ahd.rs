//! `Demosaic::Ahd` on real files: the same bytes for any thread count and backend request, a
//! different image than bilinear, and the edge-aware demosaic on sensors it does not cover.
//!
//! Runs when the CC0 corpus is present (`$FLASHRAW_CORPUS` or `<repo>/corpus`, fetched with
//! `tools/corpus/fetch.py`); skipped otherwise.

#[path = "common/fixtures.rs"]
mod fixtures;

use fixtures::Fixtures;
use flashraw::{Backend, DecodeOptions, Demosaic, FlashRaw, OutputFormat, Rect};

const BAYER: &str = "Canon/EOS 40D/_MG_0153.CR2";
const XTRANS: &str = "Fujifilm/X-T5/DSCF0021.RAF";

fn opts(output: OutputFormat, demosaic: Demosaic) -> DecodeOptions {
    DecodeOptions { output, demosaic, ..DecodeOptions::new(output) }
}

#[test]
fn ahd_is_deterministic_and_differs_from_the_other_demosaics() {
    let mut fx = Fixtures::new("ahd");
    let Some(path) = fx.get(BAYER) else { return };
    let raw = FlashRaw::open_path(&path).unwrap();
    let region = Rect { x: 400, y: 300, width: 700, height: 500 };
    for output in [OutputFormat::Rgba8, OutputFormat::LinearRgbF32] {
        let base = DecodeOptions { region: Some(region), ..opts(output, Demosaic::Ahd) };
        let reference = raw.decode(DecodeOptions { threads: Some(1), backend: Backend::Cpu, ..base.clone() }).unwrap();
        for (threads, backend) in [(Some(3), Backend::Cpu), (None, Backend::CpuSimd), (None, Backend::Auto)] {
            let again = raw.decode(DecodeOptions { threads, backend, ..base.clone() }).unwrap();
            assert!(again.data == reference.data, "{output:?}: {threads:?} {backend:?} differs");
        }
        // On the GPU the result is close to the CPU's, not identical: AHD decides with
        // thresholds, which rounding can cross (see `docs/design/ahd-demosaic.md`; the bounds
        // are those of the GPU crate's tests).
        match raw.decode(DecodeOptions { backend: Backend::Gpu, allow_software_gpu: true, ..base.clone() }) {
            Ok(f) => match (f.as_f32(), reference.as_f32()) {
                (Some(g), Some(c)) => {
                    let d = g.iter().zip(c).map(|(a, b)| (a - b).abs());
                    let worst = d.clone().fold(0.0f32, f32::max);
                    let mean = d.sum::<f32>() / c.len() as f32;
                    eprintln!("gpu vs cpu: max {worst}, mean {mean}");
                    assert!(g.len() == c.len() && worst <= 0.25 && mean <= 1e-4, "{output:?}: {worst} {mean}");
                }
                _ => {
                    let (g, c) = (f.as_u8().unwrap(), reference.as_u8().unwrap());
                    let d = g.iter().zip(c).map(|(a, b)| a.abs_diff(*b));
                    let (off, worst) = (d.clone().filter(|&d| d > 0).count(), d.max().unwrap_or(0));
                    assert!(g.len() == c.len() && worst <= 64 && off * 200 < c.len() * 3, "{output:?}: {off} {worst}");
                }
            },
            Err(flashraw::Error::GpuUnavailable(_)) => {}
            Err(e) => panic!("{e}"),
        }
        for other in [Demosaic::Bilinear, Demosaic::EdgeAware] {
            let o = raw.decode(DecodeOptions { demosaic: other, ..base.clone() }).unwrap();
            assert_eq!((o.width(), o.height()), (reference.width(), reference.height()));
            assert!(o.data != reference.data, "ahd equals {other:?}");
        }
    }
    // Whole frame: the geometry of bilinear, no warnings.
    let full = raw.decode(opts(OutputFormat::Rgba8, Demosaic::Ahd)).unwrap();
    let bil = raw.decode(opts(OutputFormat::Rgba8, Demosaic::Bilinear)).unwrap();
    assert_eq!((full.width(), full.height()), (bil.width(), bil.height()));
    assert!(full.warnings().is_empty());
}

#[test]
fn ahd_uses_the_edge_aware_demosaic_on_x_trans() {
    let mut fx = Fixtures::new("ahd x-trans");
    let Some(path) = fx.get(XTRANS) else { return };
    let raw = FlashRaw::open_path(&path).unwrap();
    let region = Rect { x: 400, y: 300, width: 300, height: 200 };
    let with = |d| DecodeOptions { region: Some(region), ..opts(OutputFormat::Rgba8, d) };
    let a = raw.decode(with(Demosaic::Ahd)).unwrap();
    let e = raw.decode(with(Demosaic::EdgeAware)).unwrap();
    assert!(a.data == e.data);
}
