//! Corpus regression test: every row of `tests/regression/*.tsv` names a corpus file
//! and the FNV-1a hash of its full decoded sensor buffer (the decode was validated
//! when the row was added).
//!
//! Needs the corpus (`$FLASHRAW_CORPUS` or `<repo>/corpus`; fetch it with
//! `tools/corpus/fetch.py`). Every row ends up passed, failed or missing, and a missing
//! row never counts as passed. By default (`FLASHRAW_CORPUS_MODE=strict`) a missing row
//! fails the test: a green run then means every hash was verified. With
//! `FLASHRAW_CORPUS_MODE=partial` (or `FLASHRAW_ALLOW_NO_CORPUS=1`) missing rows are
//! reported only. See `common/fixtures.rs` for the report file. Set
//! `FLASHRAW_REGRESSION_FILTER=substring` to narrow.

#[path = "common/fixtures.rs"]
mod fixtures;

use fixtures::Mode;
use std::path::PathBuf;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn corpus_regression() {
    let corpus = fixtures::corpus_dir();
    let mode = fixtures::mode(Mode::Strict);
    let filter = std::env::var("FLASHRAW_REGRESSION_FILTER").unwrap_or_default().to_lowercase();
    let mut rows = Vec::new();
    let mut tsvs: Vec<_> =
        std::fs::read_dir(repo().join("tests/regression")).unwrap().flatten().map(|e| e.path()).collect();
    tsvs.sort();
    for tsv in tsvs.iter().filter(|p| p.extension().is_some_and(|e| e == "tsv")) {
        for line in std::fs::read_to_string(tsv).unwrap().lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() >= 2 && c[0].to_lowercase().contains(&filter) {
                rows.push((c[0].to_string(), c[1].to_string()));
            }
        }
    }
    let failures = std::sync::Mutex::new(Vec::new());
    let missing = std::sync::Mutex::new(Vec::new());
    let failed = std::sync::Mutex::new(std::collections::BTreeSet::new());
    std::thread::scope(|s| {
        for chunk in rows.chunks(rows.len().div_ceil(8).max(1)) {
            let (failures, missing, failed, corpus) = (&failures, &missing, &failed, &corpus);
            s.spawn(move || {
                for (rel, expected) in chunk {
                    let p = corpus.join(rel);
                    if !p.exists() {
                        missing.lock().unwrap().push(rel.as_str());
                        continue;
                    }
                    // Two threads; Olympus files also with all cores, which parse the stream
                    // in several places at once.
                    let ext = p.extension().map(|e| e.to_ascii_lowercase());
                    let all_cores = ext.is_some_and(|e| e == "orf" || e == "ori");
                    for threads in [Some(2), None].into_iter().take(1 + usize::from(all_cores)) {
                        let got = flashraw::FlashRaw::open_path(&p)
                            .and_then(|r| {
                                r.decode(flashraw::DecodeOptions {
                                    threads,
                                    apply_opcodes: false,
                                    ..flashraw::DecodeOptions::new(flashraw::OutputFormat::RawU16)
                                })
                            })
                            .map(|f| {
                                // Complete files decode without recovery warnings.
                                let warn = f.warnings().iter().map(|w| format!(" [warning: {w}]")).collect::<String>();
                                f.hash_u16(flashraw::Rect::full(f.width, f.height))
                                    .map(|h| format!("{h:016x}{warn}"))
                                    .unwrap_or_default()
                            });
                        let fail = |why: String| {
                            failed.lock().unwrap().insert(rel.as_str());
                            failures.lock().unwrap().push(format!("{rel} ({threads:?}): {why}"));
                        };
                        match got {
                            Ok(h) if &h == expected => {}
                            Ok(h) => fail(format!("hash {h} != expected {expected}")),
                            Err(e) => fail(e.to_string()),
                        }
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    let failed = failed.into_inner().unwrap();
    let missing: std::collections::BTreeSet<&str> = missing.into_inner().unwrap().into_iter().collect();
    let status = |rel: &str| {
        if missing.contains(rel) {
            "missing"
        } else if failed.contains(rel) {
            "failed"
        } else {
            "passed"
        }
    };
    fixtures::report("regression", rows.iter().map(|(rel, _)| (status(rel), rel.as_str())));
    let count = |s: &str| rows.iter().filter(|(rel, _)| status(rel) == s).count();
    let (passed, missed) = (count("passed"), count("missing"));
    eprintln!(
        "{} regression rows ({mode:?} mode): {passed} passed, {} failed, {missed} missing from {}",
        rows.len(),
        count("failed"),
        corpus.display()
    );
    if passed + count("failed") == 0 {
        eprintln!("NOTHING WAS VERIFIED: no listed file is in the corpus");
    }
    assert!(failures.is_empty(), "regressions:\n{}", failures.join("\n"));
    if mode == Mode::Strict {
        assert!(!rows.is_empty(), "no regression row matches the filter {filter:?}");
        assert!(
            missed == 0,
            "{missed} of {} regression files are missing from the corpus at {} (nothing was verified for them); \
             fetch the full corpus (tools/corpus/fetch.py) or set FLASHRAW_CORPUS_MODE=partial",
            rows.len(),
            corpus.display()
        );
    }
}
