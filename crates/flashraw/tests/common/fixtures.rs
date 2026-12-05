//! Corpus fixtures: which files a test used, and which it could not find.
//!
//! `libtest` has no way to mark a test skipped at run time, so a test whose files are
//! absent still prints `ok`. This ledger is what says how much was really checked: every
//! fixture ends up `passed`, `failed` or `missing`, printed per test and, with
//! `FLASHRAW_FIXTURE_REPORT=<file>`, appended there as `status<TAB>fixture<TAB>test`. A
//! test that cannot run at all calls [`skip`] (`skipped<TAB>reason<TAB>test`).
//!
//! Modes (`FLASHRAW_CORPUS_MODE`):
//!
//! * `strict`: a missing fixture fails the test.
//! * `partial`: missing fixtures are reported and do not fail.
//! * unset: the corpus suites (regression, mutations) are strict unless
//!   `FLASHRAW_ALLOW_NO_CORPUS=1`; the other tests are partial.
//!
//! Also used by other crates of the workspace through `#[path]`.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Strict,
    Partial,
}

/// The mode for a test whose behaviour without `FLASHRAW_CORPUS_MODE` is `unset`.
pub fn mode(unset: Mode) -> Mode {
    match std::env::var("FLASHRAW_CORPUS_MODE").as_deref() {
        Ok("strict") => Mode::Strict,
        Ok("partial") => Mode::Partial,
        Ok("") | Err(_) => {
            if std::env::var("FLASHRAW_ALLOW_NO_CORPUS").is_ok_and(|v| !v.is_empty() && v != "0") {
                Mode::Partial
            } else {
                unset
            }
        }
        Ok(other) => panic!("FLASHRAW_CORPUS_MODE must be `strict` or `partial`, not `{other}`"),
    }
}

/// `$FLASHRAW_CORPUS`, or `<repo>/corpus`.
pub fn corpus_dir() -> PathBuf {
    std::env::var_os("FLASHRAW_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
}

/// Appends `(status, fixture)` lines to `$FLASHRAW_FIXTURE_REPORT`.
pub fn report<'a>(test: &str, lines: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let Some(file) = std::env::var_os("FLASHRAW_FIXTURE_REPORT").filter(|f| !f.is_empty()) else { return };
    let text: String = lines.into_iter().map(|(status, name)| format!("{status}\t{name}\t{test}\n")).collect();
    // One write in append mode, so that test processes do not interleave their lines.
    let done =
        std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = done {
        eprintln!("fixture report not written: {e}");
    }
}

/// A test that cannot run here and passes without checking anything: say so, with why.
pub fn skip(test: &str, reason: &str) {
    eprintln!("{test}: skipped: {reason}");
    report(test, [("skipped", reason)]);
}

/// The fixtures of one test; reports when dropped.
pub struct Fixtures {
    test: &'static str,
    root: PathBuf,
    mode: Mode,
    used: BTreeSet<String>,
    missing: BTreeSet<String>,
}

impl Fixtures {
    pub fn new(test: &'static str) -> Self {
        Fixtures {
            test,
            root: corpus_dir(),
            mode: mode(Mode::Partial),
            used: BTreeSet::new(),
            missing: BTreeSet::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The path of a corpus file or directory, or `None` (recorded as missing).
    pub fn get(&mut self, rel: &str) -> Option<PathBuf> {
        let path = self.root.join(rel);
        self.check(rel, path)
    }

    /// The same for a fixture outside the corpus.
    pub fn check(&mut self, name: &str, path: PathBuf) -> Option<PathBuf> {
        if path.exists() {
            self.used.insert(name.to_string());
            Some(path)
        } else {
            self.missing.insert(name.to_string());
            None
        }
    }

    /// For tests that scan the corpus instead of naming files: `found` files for `what`.
    pub fn scanned(&mut self, what: &str, found: usize) {
        let into = if found == 0 { &mut self.missing } else { &mut self.used };
        into.insert(what.to_string());
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        // A test that failed leaves none of its files verified.
        let failing = std::thread::panicking();
        let done = if failing { "failed" } else { "passed" };
        report(
            self.test,
            self.used.iter().map(|n| (done, n.as_str())).chain(self.missing.iter().map(|n| ("missing", n.as_str()))),
        );
        let (passed, failed) = if failing { (0, self.used.len()) } else { (self.used.len(), 0) };
        eprintln!("{}: fixtures {passed} passed, {failed} failed, {} missing", self.test, self.missing.len());
        for name in &self.missing {
            eprintln!("{}: missing {name}", self.test);
        }
        if !failing && self.mode == Mode::Strict && !self.missing.is_empty() {
            panic!("{}: {} fixtures are missing from {}", self.test, self.missing.len(), self.root.display());
        }
    }
}
