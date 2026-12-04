//! End-to-end check of the speculative Olympus path through the public API.
//!
//! The corpus regression pins the sensor hash of every known file. It decodes with two threads,
//! which deliberately falls back to the reservoir. This test decodes the same files with all
//! cores, which is the path that uses speculative blocks, and compares the hash to the pinned
//! value. It needs the corpus, so it is ignored by default; run it before a release:
//!
//! ```sh
//! cargo test --release -p flashraw --test olympus_speculative -- --ignored --nocapture
//! ```

use flashraw::{DecodeOptions, FlashRaw, Rect};
use std::path::PathBuf;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the Olympus corpus; run before release"]
fn olympus_speculative_matches_regression() {
    let corpus = std::env::var("FLASHRAW_CORPUS").map(PathBuf::from).unwrap_or_else(|_| repo().join("corpus"));
    let filter = std::env::var("FLASHRAW_REGRESSION_FILTER").unwrap_or_default().to_lowercase();
    let tsv = repo().join("tests/regression/olympus.tsv");
    let mut checked = 0usize;
    let mut missing = 0usize;
    for line in std::fs::read_to_string(&tsv).unwrap().lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let c: Vec<&str> = line.split('\t').collect();
        let (rel, expected) = (c[0], c[1]);
        if !filter.is_empty() && !rel.to_lowercase().contains(&filter) {
            continue;
        }
        let path = corpus.join(rel);
        if !path.exists() {
            missing += 1;
            continue;
        }
        let frame = FlashRaw::open_path(&path)
            .and_then(|raw| raw.decode(DecodeOptions { threads: None, apply_opcodes: false, ..Default::default() }))
            .unwrap_or_else(|e| panic!("{rel}: {e}"));
        let got =
            frame.hash_u16(Rect::full(frame.width, frame.height)).unwrap_or_else(|| panic!("{rel}: no sensor hash"));
        assert_eq!(format!("{got:016x}"), expected, "{rel}: speculative decode hash");
        checked += 1;
    }
    eprintln!("{checked} Olympus files decoded with all cores match the pinned hashes ({missing} missing)");
    assert!(checked > 0, "no Olympus corpus file was found under {}", corpus.display());
}
