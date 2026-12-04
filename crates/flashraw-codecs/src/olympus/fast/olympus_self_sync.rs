//! Experiment: does the Olympus entropy decoder self-synchronize?
//!
//! The reference decoder records the bit position and entropy state at every non-edge symbol
//! boundary of a row. A speculative decoder then starts at a random bit position (or at a true
//! boundary with a wrong state) and decodes forward with the same reservoir. A start is
//! synchronized when the speculative decoder lands exactly on a recorded boundary with the same
//! `wbits`, `run` bucket and channel parity; from there the two decoders are identical until the
//! row edge.
//!
//! Run (the body is the compressed stream after the ORF stream header):
//!
//! ```sh
//! OLY_BENCH_BODY=reference/olympus/20mp-12bit.body \
//! OLY_BENCH_W=5220 OLY_BENCH_H=3912 \
//! cargo test --release -p flashraw-codecs --lib self_sync -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `OLY_SELF_SYNC_PER_ROW` (default 3) controls how many samples of each category are taken per
//! row. The test only measures synchronization; it does not run the parallel decoder.
//!
//! First results (3 samples per row, Apple M2 Pro, `arbitrary/default`, i.e. a random bit position,
//! zero initial `wbits`/`run`, both parities tried, 8-symbol confirmation):
//!
//! | file | sync | median symbols | p95 |
//! |---|---|---:|---:|
//! | OM-1 II 20 MP, 12-bit | 98.0% | 71 | 738 |
//! | OM-1 II 50 MP, 14-bit | 99.1% | 59 | 529 |
//! | E-3 10 MP | 66.1% | 310 | 1399 |
//!
//! Starting at a true boundary with the correct parity but zero state synchronizes only ~48% of
//! the time; trying both parities brings that to ~98%. A wrong random initial state is worse
//! (~76% on the 20 MP file), while guessing the edge width (`wbits = 4`) is slightly better than
//! zero (98.5%, median 55). The decoder therefore self-synchronizes well enough to make a
//! checkpoint-based speculative decoder plausible, but the sync distance is content-dependent.

//! Stage 2 prototype (`speculative_checkpoints`, still ignored): block workers ignore EDGE, store
//! residuals, and emit parity-free checkpoints every K symbols; a sequential stitcher merges a
//! position-sorted checkpoint list, copies residuals in parallel segments, and decodes the
//! remainder (including EDGE) sequentially. Measured with 32 KiB blocks, 32768 symbols/worker,
//! K=96, Apple M2 Pro:
//!
//! | file | reference entropy | speculative entropy | full (sequential prediction) | copied |
//! |---|---:|---:|---:|---:|
//! | OM-1 II 20 MP, 12-bit | 67 ms | **26.3 ms** | 53.4 ms | 89.3% |
//! | OM-1 II 50 MP, 14-bit | 169 ms | **58.0 ms** | 125.3 ms | 94.8% |
//! | OM-1 20 MP | 64.8 ms | **29.4 ms** | 56.5 ms | 87.4% |
//! | E-3 10 MP | 32.1 ms | 28.2 ms | 43.0 ms | 55.0% |
//! | E-M1 II 20 MP | 61.0 ms | 86.3 ms | 113.2 ms | 13.6% |
//! | E-M5 III 20 MP | 60.5 ms | 77.3 ms | 103.9 ms | 25.6% |
//!
//! The stitched entropy is bit-exact on all six files (asserted against the sequential decoder).
//! The two E-M1/E-M5 files self-synchronize only 13%/24% from a random start, so speculation must
//! be gated by a cheap probe and fall back to the production decoder. Row re-sync after EDGE is
//! the main remaining cost: mean 428 / median 170 / p95 1900 fallback symbols per row on the
//! OM-1 II 20 MP file (50 MP: 331/130/1914; OM-1: 533/465/1312), much worse than a fresh random
//! start (55-71). Smaller blocks do not fix it; the E-3 has 385 rows with no match at all.

//! Stage 3 (pipeline, NEON, extra starts, probe), OM-1 II 20 MP, 32 KiB blocks, 32768
//! symbols/worker, K=96:
//!
//! * Pipeline prediction with the stitching (serial band copies): stitch+predict wall is 26.3 ms;
//!   adding the worker and index phases gives 38.7 ms full. Prediction is now the bound.
//! * Explicit NEON smoothing+prediction: 24.5 ms vs 25.5 ms scalar, only ~4%. Four lanes collapse
//!   the four independent scalar chains, so the ILP loss mostly cancels the SIMD gain.
//! * Extra fresh trajectories every 0.5-4 KiB improve row re-sync only from median 170 to 131-162
//!   symbols, while speculative work grows to 1.5-5x and entropy to 29-120 ms: rejected.
//! * Per-symbol `used` for an exact row-end jump reduces fallback by ~1% but adds 20 MB and costs
//!   ~6 ms in cache/stitch: rejected.
//! * A 5% block probe costs ~2.3 ms and sees 79.3% coverage on the good file (decision:
//!   speculative). It sees 11.8%/10.4% on E-M1 II/E-M5 III and 25.2% on E-3, correctly choosing
//!   the sequential fallback there (probe cost 4.8/4.9/2.2 ms).
//!
//! The <30 ms entropy target is met on the OM-1 files (23.4-24.7 ms). <20 ms is not reached: the
//! remaining cost is the EDGE re-sync fallback (~2.1 M symbols) and the serial band stitching.
//! Overlapping the worker/index phases with the 26 ms prediction pipeline should bring full below
//! 35 ms without changing the entropy algorithm.

//! Stage 4:
//!
//! * Two even/odd-row prediction threads do not help (23.9 ms vs 25.9 ms scalar, 20 MP): each
//!   thread keeps only two of the four chains and loses ILP. Splitting all the way to the four
//!   (row parity, column parity) chains does work: four single-chain threads give **13.9 ms** on
//!   the 20 MP file and **34.1 ms** on the 50 MP file (scalar: 25.9/62.8 ms). The strided access and
//!   false sharing are acceptable. NEON is 23.6 ms, slower than the four-thread scalar version;
//!   this predictor is latency-bound per chain, so core-level splitting wins over SIMD.
//! * The four-thread prediction pipeline is 18.4 ms wall on 20 MP (stitch+copy+prediction), and
//!   38.1 ms on 50 MP. Adding the worker and index phases gives 30.0/70.4 ms full. The remaining
//!   ~11 ms on 20 MP is the worker/index barrier; streaming block results into the stitcher should
//!   approach the 18.4 ms wall, i.e. roughly 20-22 ms full for the OM-1 II 20 MP file.
//! * The 5% block probe costs ~2.4 ms on the good file and decides speculative; it rejects
//!   E-M1 II/E-M5 III (11.8%/10.4%) and E-3 (25.2%). An early-abort probe and reuse of the
//!   already-confirmed rows are still needed for the 3-5% fallback overhead target.
//! * Truncated/corrupt streams and non-Olympus-corpus coverage are not part of this prototype yet.

//!
//! Stage 5 (chunked streaming, dedicated copy thread, four prediction workers):
//!
//! * Workers for chunk c+1 run while the resumable stitcher processes chunk c. The phase barrier
//!   is gone: the first worker chunk costs only ~1.1-1.3 ms before stitching starts, and the wait
//!   for the next chunk is mostly hidden. Each chunk has its own checkpoint list; there is no
//!   global sort. Segments are copied by a dedicated thread that forwards bands to the four
//!   prediction workers, so the stitcher no longer performs the copy itself.
//! * OM-1 II 20 MP: streaming total **23.7 ms** (chunk 64 blocks, 8 worker threads; first workers
//!   1.1 ms, stitcher 17.6 ms, wait 0.4 ms, 89.3% of non-edge symbols copied). This is down from
//!   the 30.0 ms two-phase full, but still above the 20-22 ms target: the chunk-boundary fallback
//!   (~0.4 M extra symbols), the dedicated copy thread's backpressure and the band tail limit it.
//! * OM-1 II 50 MP: streaming total **52.3 ms** (target 40-50), vs 67.7 ms two-phase and 165.7 ms
//!   production.
//! * Four-chain prediction is the key: 13.9 ms on 20 MP and 33.5 ms on 50 MP. The four-thread
//!   pipeline wall is 18.4/36.9 ms; streaming removes most of the worker barrier.
//! * Still open: zero-copy residual segments (the copy thread and the 0.4 M extra fallback symbols
//!   are the remaining ~3-5 ms), adaptive fallback integration, and truncated/corrupt-stream tests.
//!
//! Stage 6 (zero-copy, chunk-crossing bands, adaptive fallback):
//!
//! * Residuals are no longer copied into a contiguous `codes` buffer. The stitcher emits a band
//!   descriptor of spans (a block fragment or a fallback run) and the four prediction workers read
//!   block residuals directly. `west`, `nw` and the smoothing term carry across spans, so a row can
//!   be assembled from several blocks. Blocks are reference counted per band: a band keeps the
//!   `Arc<BlockResult>`s it uses, and the stitcher drops its own reference when the block's
//!   checkpoint frontier is exhausted. There is no dedicated copy thread.
//! * Checkpoints are merged online with a min-heap over per-block frontiers, keyed by absolute bit
//!   position. There is no global sort and no need to finish a chunk at a band boundary: a band may
//!   take spans from several chunks, and unused checkpoints from earlier chunks are kept. Coverage
//!   returns to the non-streaming value (89.2% on the 20 MP file, 94.6% on the 50 MP file) instead
//!   of losing ~0.4 M symbols at chunk boundaries.
//! * The first chunk is small (32 blocks) so startup latency and the adaptive probe are cheap;
//!   later chunks are 64 blocks. Prefetch depth 1 is enough on 20 MP; 50 MP prefers 48-80 block
//!   chunks with prefetch 2. The 8 worker threads, 4 prediction threads and stitcher are kept off
//!   each other with `QOS_CLASS_UTILITY` on macOS (background QoS is disastrous: speculation then
//!   lands on the efficiency cores).
//! * Adaptive fallback: after 96 rows the pipeline checks non-edge coverage at every band boundary.
//!   Below 40% it stops, drains prediction, and resumes the production reservoir decoder from the
//!   exact row, bit position and channel state; rows already predicted are reused and the resumed
//!   stage pipelines entropy and prediction like production. On the E-M1 II and E-M5 III files
//!   coverage is 0.28%, speculation aborts at row 96, and total time is within ~0-2% of the entropy
//!   reference. On the E-3 coverage is 0.90% and the overhead is ~3.6%. On the OM-1 files coverage
//!   is 87-95% and speculation runs to the end.
//! * Results (Apple M2 Pro, 12 logical cores, 32 KiB blocks, 32768 symbols/worker, step 96):
//!
//! | file | entropy reference | zero-copy total | coverage | note |
//! |---|---:|---:|---:|---|
//! | OM-1 II 20 MP | 67.6 ms | **21.1 ms** | 89.2% | target 18-20 not reached |
//! | OM-1 II 50 MP | 169.2 ms | **44.5-46.4 ms** | 94.6% | chunk 48, prefetch 2 |
//! | OM-1 20 MP | 63.8 ms | **20.0 ms** | 87.3% | at target |
//! | E-M1 II 20 MP | 58.9 ms | **58.4 ms** | 0.28%, abort row 96 | adaptive |
//! | E-M5 III 20 MP | 59.7 ms | **59.4 ms** | 0.28%, abort row 96 | adaptive |
//! | E-3 10 MP | 31.4 ms | **32.5 ms** | 0.90%, abort row 96 | +3.6% |
//!
//! The reference column is `band_reservoir` alone (entropy), so the total also includes prediction
//! and is not a like-for-like ratio; the production pipelined decoder is roughly that entropy time
//! plus a small tail. The 20 MP target is limited by post-EDGE fallback (~2.2 M sequential symbols)
//! and by the stitcher and prediction stages sharing the cores: prediction costs ~16 ms per thread
//! and the stitcher ~15-19 ms. EDGE-aware restart was measured before implementing it: row lengths
//! are predictable only to a median of 190 bits with the same-parity predictor (92% within 512
//! bits), too coarse to place a speculative start reliably, so it remains an open experiment.
//! * Correctness: all six corpus bodies match the production `fast::decode` bit for bit, including
//!   odd height; truncated bodies and zero-padded copies of the same streams decode identically;
//!   two simultaneous decodes match. Cancellation, memory limits and corrupt-stream recovery remain
//!   in the production wrapper, which this experiment does not replace.

use super::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

/// Entropy state at a symbol boundary. `run` holds the 0/1/2/3 bucket.
#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    wbits: [u32; 2],
    run: [i32; 2],
    parity: usize,
}

fn bucket(run: i32) -> i32 {
    run.min(3)
}

fn state_of(c0: &Chan, c1: &Chan, parity: usize) -> State {
    State { wbits: [c0.wbits, c1.wbits], run: [bucket(c0.run), bucket(c1.run)], parity }
}

fn matches(trace: &State, wbits: [u32; 2], run: [i32; 2], parity: usize) -> bool {
    trace.wbits == wbits && trace.run == [bucket(run[0]), bucket(run[1])] && trace.parity == parity
}

/// Parity-free state: `next` is the channel of the next symbol, `other` the other one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Canon {
    next: (u32, i32),
    other: (u32, i32),
}

fn canon_of(s: &State) -> Canon {
    let other = 1 - s.parity;
    Canon { next: (s.wbits[s.parity], s.run[s.parity]), other: (s.wbits[other], s.run[other]) }
}

fn canon_spec(wbits: [u32; 2], run: [i32; 2], parity: usize) -> Canon {
    let other = 1 - parity;
    Canon { next: (wbits[parity], bucket(run[parity])), other: (wbits[other], bucket(run[other])) }
}

/// Parse one non-edge symbol; only `glc` and `used` are needed by the speculative decoder.
#[inline(always)]
fn read_symbol(w: u64, wb: u32) -> (u32, u32) {
    let win = w << 3;
    let z = win.leading_zeros();
    if z < 12 {
        let rem = ((win << (z + 1)) >> (64 - wb)) as u32;
        (rem | (z << wb), 4 + z + wb)
    } else {
        let t = win << 12;
        let skip = 15 - wb;
        let high = ((t >> 1) >> (63 - skip)) as u32;
        let rem = (((t << skip) << 1) >> (64 - wb)) as u32;
        (rem | (high << wb), 31)
    }
}

#[inline(always)]
fn update_channel(run: &mut i32, wbits: &mut u32, glc: u32) {
    let hb = 32 - (glc & 0xFFFF).leading_zeros() as i32;
    let small = glc <= 16;
    *run = if small { *run + 1 } else { 0 };
    *wbits = u32::from(if *run >= RUN_SWITCH { RUN_WIDTHS[hb as usize & 31] } else { BASE_WIDTHS[hb as usize & 31] });
}

/// The number of further symbols a candidate synchronization must reproduce.
const CONFIRM: usize = 8;

/// Verify a candidate match forward against the recorded boundaries.
fn confirm(
    d: &[u8],
    pos: u64,
    wbits: [u32; 2],
    run: [i32; 2],
    parity: usize,
    trace: &HashMap<u64, State>,
    row_end: u64,
) -> bool {
    let mut bits = Bits::new(d, pos);
    let mut wbits = wbits;
    let mut run = run;
    let mut parity = parity;
    for _ in 0..CONFIRM {
        if bits.pos() >= row_end {
            return true;
        }
        if bits.nbits < 31 {
            bits.refill::<false>(d);
        }
        let (glc, used) = read_symbol(bits.buf, wbits[parity]);
        bits.buf <<= used;
        bits.nbits -= used;
        update_channel(&mut run[parity], &mut wbits[parity], glc);
        parity ^= 1;
        if bits.pos() >= row_end {
            return true;
        }
        let Some(r) = trace.get(&bits.pos()) else { return false };
        if !matches(r, wbits, run, parity) {
            return false;
        }
    }
    true
}

fn try_sync(
    d: &[u8],
    start: u64,
    init: State,
    trace: &HashMap<u64, State>,
    row_end: u64,
    max_steps: usize,
) -> (bool, u32, bool) {
    if let Some(r) = trace.get(&start) {
        if matches(r, init.wbits, init.run, init.parity)
            && confirm(d, start, init.wbits, init.run, init.parity, trace, row_end)
        {
            return (true, 0, true);
        }
    }
    let mut bits = Bits::new(d, start);
    let mut wbits = init.wbits;
    let mut run = init.run;
    let mut parity = init.parity;
    let mut hit = false;
    for step in 1..=max_steps {
        if bits.pos() >= row_end {
            break;
        }
        if bits.nbits < 31 {
            bits.refill::<false>(d);
        }
        let (glc, used) = read_symbol(bits.buf, wbits[parity]);
        bits.buf <<= used;
        bits.nbits -= used;
        update_channel(&mut run[parity], &mut wbits[parity], glc);
        parity ^= 1;
        let pos = bits.pos();
        if let Some(r) = trace.get(&pos) {
            hit = true;
            if matches(r, wbits, run, parity) && confirm(d, pos, wbits, run, parity, trace, row_end) {
                return (true, step as u32, true);
            }
        }
    }
    (false, max_steps as u32, hit)
}

fn try_both(
    d: &[u8],
    start: u64,
    wbits: [u32; 2],
    run: [i32; 2],
    trace: &HashMap<u64, State>,
    row_end: u64,
    max_steps: usize,
) -> (bool, u32, bool) {
    let a = try_sync(d, start, State { wbits, run, parity: 0 }, trace, row_end, max_steps);
    if a.0 {
        return a;
    }
    let b = try_sync(d, start, State { wbits, run, parity: 1 }, trace, row_end, max_steps);
    if b.0 {
        return b;
    }
    (false, a.1.min(b.1), a.2 || b.2)
}

fn confirm_canon(
    d: &[u8],
    pos: u64,
    wbits: [u32; 2],
    run: [i32; 2],
    parity: usize,
    trace: &HashMap<u64, State>,
    row_end: u64,
) -> bool {
    let mut bits = Bits::new(d, pos);
    let mut wbits = wbits;
    let mut run = run;
    let mut parity = parity;
    for _ in 0..CONFIRM {
        if bits.pos() >= row_end {
            return true;
        }
        if bits.nbits < 31 {
            bits.refill::<false>(d);
        }
        let (glc, used) = read_symbol(bits.buf, wbits[parity]);
        bits.buf <<= used;
        bits.nbits -= used;
        update_channel(&mut run[parity], &mut wbits[parity], glc);
        parity ^= 1;
        if bits.pos() >= row_end {
            return true;
        }
        let Some(r) = trace.get(&bits.pos()) else { return false };
        if canon_of(r) != canon_spec(wbits, run, parity) {
            return false;
        }
    }
    true
}

fn try_sync_canon(
    d: &[u8],
    start: u64,
    init: Canon,
    trace: &HashMap<u64, State>,
    row_end: u64,
    max_steps: usize,
) -> (bool, u32, bool) {
    let mut wbits = [init.next.0, init.other.0];
    let mut run = [init.next.1, init.other.1];
    let mut parity = 0usize;
    if let Some(r) = trace.get(&start) {
        if canon_of(r) == canon_spec(wbits, run, parity) && confirm_canon(d, start, wbits, run, parity, trace, row_end)
        {
            return (true, 0, true);
        }
    }
    let mut bits = Bits::new(d, start);
    let mut hit = false;
    for step in 1..=max_steps {
        if bits.pos() >= row_end {
            break;
        }
        if bits.nbits < 31 {
            bits.refill::<false>(d);
        }
        let (glc, used) = read_symbol(bits.buf, wbits[parity]);
        bits.buf <<= used;
        bits.nbits -= used;
        update_channel(&mut run[parity], &mut wbits[parity], glc);
        parity ^= 1;
        let pos = bits.pos();
        if let Some(r) = trace.get(&pos) {
            hit = true;
            if canon_of(r) == canon_spec(wbits, run, parity)
                && confirm_canon(d, pos, wbits, run, parity, trace, row_end)
            {
                return (true, step as u32, true);
            }
        }
    }
    (false, max_steps as u32, hit)
}

#[derive(Default)]
struct Category {
    tests: u64,
    success: u64,
    hit: u64,
    steps: Vec<u32>,
}

impl Category {
    fn add(&mut self, (ok, steps, hit): (bool, u32, bool)) {
        self.tests += 1;
        if ok {
            self.success += 1;
            self.steps.push(steps);
        }
        if hit {
            self.hit += 1;
        }
    }

    fn report(&mut self, name: &str) {
        self.steps.sort_unstable();
        let pct = |n: u64| 100.0 * n as f64 / self.tests.max(1) as f64;
        let pickup = |q: f64| {
            if self.steps.is_empty() {
                0.0
            } else {
                let i = ((self.steps.len() - 1) as f64 * q) as usize;
                f64::from(self.steps[i])
            }
        };
        let mean = if self.steps.is_empty() {
            0.0
        } else {
            self.steps.iter().map(|&s| f64::from(s)).sum::<f64>() / self.steps.len() as f64
        };
        println!(
            "{name:<20} tests {:>6}  sync {:>7.2}%  pos-hit {:>7.2}%  steps mean {:>7.1} median {:>6.1} p95 {:>6.1}",
            self.tests,
            pct(self.success),
            pct(self.hit),
            mean,
            pickup(0.5),
            pickup(0.95)
        );
    }
}

/// Predict one row parity (all even or all odd rows) with two column chains.
fn predict_parity(codes: &[i32], out: &mut [u16], w: usize, h: usize, parity: usize) {
    let zero = vec![0u16; w];
    let mut r = parity;
    while r < h {
        if r >= 2 {
            let (before, rest) = out.split_at_mut(r * w);
            let north = &before[(r - 2) * w..(r - 1) * w];
            row_single(&codes[r * w..(r + 1) * w], north, &mut rest[..w]);
        } else {
            row_single(&codes[r * w..(r + 1) * w], &zero, &mut out[r * w..(r + 1) * w]);
        }
        r += 2;
    }
}

fn predict_codes_parity(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    predict_parity(codes, &mut out, w, h, 0);
    predict_parity(codes, &mut out, w, h, 1);
    out
}

fn predict_parity_thread(codes: &[i32], base: usize, w: usize, h: usize, parity: usize) {
    let zero = vec![0u16; w];
    let mut r = parity;
    while r < h {
        let north: &[u16] = if r >= 2 {
            // SAFETY: this thread only reads rows of its own parity, which it wrote earlier.
            unsafe { std::slice::from_raw_parts((base as *const u16).add((r - 2) * w), w) }
        } else {
            &zero
        };
        // SAFETY: this thread only writes rows of its own parity; the other parity thread writes
        // disjoint rows.
        let dst = unsafe { std::slice::from_raw_parts_mut((base as *mut u16).add(r * w), w) };
        row_single(&codes[r * w..(r + 1) * w], north, dst);
        r += 2;
    }
}

/// One combination of row parity and column parity: a single dependency chain.
fn row_col_parity(codes: &[i32], north: &[u16], out: &mut [u16], w: usize, col_parity: usize) {
    let mut west = 0i32;
    let mut nw = 0i32;
    let mut smooth = 0i32;
    let mut c = col_parity;
    while c < w {
        let n = i32::from(north[c]);
        let raw = codes[c];
        let code = raw >> 2;
        let r = raw.wrapping_add(smooth.wrapping_mul(4));
        smooth = smooth.wrapping_mul(4).wrapping_add(code.wrapping_mul(3)) >> 5;
        west = r.wrapping_add(predict(west, n, nw));
        out[c] = west as u16;
        nw = n;
        c += 2;
    }
}

fn predict_col_thread(codes: &[i32], base: usize, w: usize, h: usize, row_parity: usize, col_parity: usize) {
    let zero = vec![0u16; w];
    let mut r = row_parity;
    while r < h {
        let north: &[u16] = if r >= 2 {
            // SAFETY: same row parity, written earlier by this thread.
            unsafe { std::slice::from_raw_parts((base as *const u16).add((r - 2) * w), w) }
        } else {
            &zero
        };
        // SAFETY: rows and columns are disjoint between the four parity threads.
        let dst = unsafe { std::slice::from_raw_parts_mut((base as *mut u16).add(r * w), w) };
        row_col_parity(&codes[r * w..(r + 1) * w], north, dst, w, col_parity);
        r += 2;
    }
}

fn predict_codes_four_serial(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    for rp in 0..2 {
        for cp in 0..2 {
            predict_col_thread(codes, base, w, h, rp, cp);
        }
    }
    out
}

fn predict_codes_four(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    std::thread::scope(|scope| {
        for rp in 0..2 {
            for cp in 0..2 {
                scope.spawn(move || predict_col_thread(codes, base, w, h, rp, cp));
            }
        }
    });
    out
}

fn predict_codes_parity_parallel(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    std::thread::scope(|scope| {
        scope.spawn(|| predict_parity_thread(codes, base, w, h, 0));
        scope.spawn(|| predict_parity_thread(codes, base, w, h, 1));
    });
    out
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[inline(always)]
fn predict4_neon(
    a: std::arch::aarch64::int32x4_t,
    b: std::arch::aarch64::int32x4_t,
    c: std::arch::aarch64::int32x4_t,
) -> std::arch::aarch64::int32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let g = vdupq_n_s32(32);
        let lo = vminq_s32(a, b);
        let hi = vmaxq_s32(a, b);
        let sum = vaddq_s32(a, b);
        let flat = vandq_u32(vcleq_s32(vabsq_s32(vsubq_s32(b, c)), g), vcleq_s32(vabsq_s32(vsubq_s32(a, c)), g));
        let inside = vbslq_s32(flat, vshrq_n_s32::<1>(sum), vsubq_s32(sum, c));
        let outside = vbslq_s32(vcgeq_s32(c, hi), lo, hi);
        let between = vandq_u32(vcgtq_s32(c, lo), vcltq_s32(c, hi));
        vbslq_s32(between, inside, outside)
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
fn rows_pair_neon(codes: [&[i32]; 2], north: [&[u16]; 2], out: [&mut [u16]; 2]) {
    use std::arch::aarch64::*;
    let [cd0, cd1] = codes;
    let [n0, n1] = north;
    let [o0, o1] = out;
    let w = o0.len();
    let (cd0, cd1, n0, n1, o1) = (&cd0[..w], &cd1[..w], &n0[..w], &n1[..w], &mut o1[..w]);
    unsafe {
        let mut west = vdupq_n_s32(0);
        let mut nw = vdupq_n_s32(0);
        let mut smooth = vdupq_n_s32(0);
        for i in 0..w / 2 {
            let c = 2 * i;
            let p0 = (n0.as_ptr().add(c) as *const u32).read_unaligned();
            let p1 = (n1.as_ptr().add(c) as *const u32).read_unaligned();
            let north16 = vcreate_u16(u64::from(p0) | (u64::from(p1) << 32));
            let n = vreinterpretq_s32_u32(vmovl_u16(north16));
            let raw = vcombine_s32(vld1_s32(cd0.as_ptr().add(c)), vld1_s32(cd1.as_ptr().add(c)));
            let code = vshrq_n_s32::<2>(raw);
            let r = vaddq_s32(raw, vshlq_n_s32::<2>(smooth));
            smooth = vshrq_n_s32::<5>(vaddq_s32(vshlq_n_s32::<2>(smooth), vaddq_s32(code, vshlq_n_s32::<1>(code))));
            west = vaddq_s32(r, predict4_neon(west, n, nw));
            let packed = core::mem::transmute::<int16x4_t, u64>(vmovn_s32(west));
            (o0.as_mut_ptr().add(c) as *mut u32).write_unaligned(packed as u32);
            (o1.as_mut_ptr().add(c) as *mut u32).write_unaligned((packed >> 32) as u32);
            nw = n;
        }
        if w % 2 == 1 {
            let c = w - 1;
            let mut sm0 = vgetq_lane_s32::<0>(smooth);
            let mut sm2 = vgetq_lane_s32::<2>(smooth);
            o0[c] = res_one(cd0[c], &mut sm0, vgetq_lane_s32::<0>(west), i32::from(n0[c]), vgetq_lane_s32::<0>(nw));
            o1[c] = res_one(cd1[c], &mut sm2, vgetq_lane_s32::<2>(west), i32::from(n1[c]), vgetq_lane_s32::<2>(nw));
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
fn predict_codes_neon(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    let zero = vec![0u16; w];
    let mut r0 = 0;
    while r0 < h {
        let rows = BAND_ROWS.min(h - r0);
        let band_codes = &codes[r0 * w..(r0 + rows) * w];
        let mut r = 0;
        while r < rows {
            let row = r0 + r;
            let (before, rest) = out.split_at_mut(row * w);
            let (n0, n1) = if row >= 2 {
                let b = &before[(row - 2) * w..];
                (&b[..w], &b[w..2 * w])
            } else {
                (zero.as_slice(), zero.as_slice())
            };
            if r + 1 < rows {
                let (o0, o1) = rest[..2 * w].split_at_mut(w);
                rows_pair_neon(
                    [&band_codes[r * w..(r + 1) * w], &band_codes[(r + 1) * w..(r + 2) * w]],
                    [n0, n1],
                    [o0, o1],
                );
            } else {
                row_single(&band_codes[r * w..(r + 1) * w], n0, &mut rest[..w]);
            }
            r += 2;
        }
        r0 += rows;
    }
    out
}

#[cfg(feature = "rayon")]
#[allow(clippy::too_many_arguments)]
fn predict_four_band(codes_ptr: usize, base: usize, w: usize, h: usize, r0: usize, rows: usize, rp: usize, cp: usize) {
    let codes = unsafe { std::slice::from_raw_parts(codes_ptr as *const i32, w * h) };
    let zero = vec![0u16; w];
    let mut r = r0 + rp;
    while r < r0 + rows {
        let north: &[u16] = if r >= 2 {
            // SAFETY: the same row/column-parity worker wrote this row earlier; bands arrive in order.
            unsafe { std::slice::from_raw_parts((base as *const u16).add((r - 2) * w), w) }
        } else {
            &zero
        };
        // SAFETY: the four workers write disjoint rows and columns.
        let dst = unsafe { std::slice::from_raw_parts_mut((base as *mut u16).add(r * w), w) };
        row_col_parity(&codes[r * w..(r + 1) * w], north, dst, w, cp);
        r += 2;
    }
}

#[cfg(feature = "rayon")]
fn run_pipeline_four(
    d: &[u8],
    w: usize,
    h: usize,
    blocks: &[BlockResult],
    gcps: &[Gcp],
) -> (Vec<i32>, StitchStats, Vec<u16>) {
    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    let (codes, stats) = std::thread::scope(|scope| {
        let mut senders = Vec::new();
        let mut handles = Vec::new();
        for rp in 0..2 {
            for cp in 0..2 {
                let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, usize, usize)>(8);
                senders.push(tx);
                handles.push(scope.spawn(move || {
                    while let Ok((ptr, r0, rows)) = rx.recv() {
                        predict_four_band(ptr, base, w, h, r0, rows, rp, cp);
                    }
                }));
            }
        }
        let (codes, stats) = stitch_core(d, w, h, blocks, gcps, u64::MAX, |out, segs, r0, rows| {
            copy_segments_serial(out, blocks, segs);
            let ptr = out.as_ptr() as usize;
            for tx in &senders {
                let _ = tx.send((ptr, r0, rows));
            }
        });
        drop(senders);
        for handle in handles {
            handle.join().unwrap();
        }
        (codes, stats)
    });
    (codes, stats, out)
}

/// Stop stitching at each band and hand the completed codes to a prediction thread.
#[cfg(feature = "rayon")]
fn run_pipeline(
    d: &[u8],
    w: usize,
    h: usize,
    blocks: &[BlockResult],
    gcps: &[Gcp],
) -> (Vec<i32>, StitchStats, Vec<u16>) {
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, usize, usize)>(8);
        let handle = scope.spawn(move || {
            let mut out = vec![0u16; w * h];
            let zero = vec![0u16; w];
            while let Ok((ptr, r0, rows)) = rx.recv() {
                // SAFETY: the stitcher sends a band only after writing it, and never writes that
                // band again. This thread reads only `r0..r0+rows`, so the accesses are disjoint.
                let codes = unsafe { std::slice::from_raw_parts(ptr as *const i32, w * h) };
                predict_band(&mut out, &zero, w, r0, rows, &codes[r0 * w..(r0 + rows) * w]);
            }
            out
        });
        let (codes, stats) = stitch_core(d, w, h, blocks, gcps, u64::MAX, |out, segs, r0, rows| {
            copy_segments_serial(out, blocks, segs);
            let ptr = out.as_ptr() as usize;
            let _ = tx.send((ptr, r0, rows));
        });
        drop(tx);
        let out = handle.join().unwrap();
        (codes, stats, out)
    })
}

/// Resumable stitcher for the streaming pipeline. Checkpoints are supplied per block chunk; the
/// bit position and channel state carry across chunks.
struct Stitcher {
    bits: Bits,
    c0: Chan,
    c1: Chan,
    row: usize,
    out: Vec<i32>,
    stats: StitchStats,
    band_segments: Vec<Segment>,
    band_start: usize,
}

impl Stitcher {
    fn new(d: &[u8], w: usize, h: usize) -> Self {
        Stitcher {
            bits: Bits::new(d, 0),
            c0: Chan::default(),
            c1: Chan::default(),
            row: 0,
            out: vec![0i32; w * h],
            stats: StitchStats::default(),
            band_segments: Vec::new(),
            band_start: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stitch_chunk<F: FnMut(&mut [i32], &[Segment], usize, usize)>(
        &mut self,
        d: &[u8],
        w: usize,
        h: usize,
        blocks: &[BlockResult],
        gcps: &[Gcp],
        stop_bit: u64,
        mut band_done: F,
    ) {
        let mut cursor = 0usize;
        while self.row < h {
            let row = self.row;
            let row_start = self.bits.pos();
            // Stop only at a band boundary: segments in a band all reference the same chunk's
            // blocks, and the band is flushed before the next chunk starts.
            if row_start > stop_bit && row % BAND_ROWS == 0 {
                break;
            }
            let row_safe = row_start + 31 * w as u64 + 128 <= 8 * d.len() as u64;
            let mut row_pre = 0u32;
            let mut row_matched = false;
            let mut col = 0;
            while col < w {
                if col >= 2 {
                    let pos = self.bits.pos();
                    while cursor < gcps.len() && gcps[cursor].pos < pos {
                        cursor += 1;
                    }
                    let mut k = cursor;
                    let mut found = None;
                    while k < gcps.len() && gcps[k].pos == pos {
                        self.stats.checked += 1;
                        let g = gcps[k];
                        let cps = &blocks[g.block as usize].checkpoints;
                        let cp = cps[g.cp as usize];
                        if cp.state == canon_spec([self.c0.wbits, self.c1.wbits], [self.c0.run, self.c1.run], col & 1) {
                            found = Some((g.block as usize, g.cp as usize));
                            break;
                        }
                        k += 1;
                    }
                    if found.is_none() {
                        cursor = k;
                    }
                    if let Some((bi, ci)) = found {
                        let cps = &blocks[bi].checkpoints;
                        let cp = cps[ci];
                        let remaining = w - col;
                        let mut ci2 = ci;
                        while ci2 + 1 < cps.len() {
                            let take = (cps[ci2 + 1].res_index - cp.res_index) as usize;
                            if take <= remaining {
                                ci2 += 1;
                            } else {
                                break;
                            }
                        }
                        let cp2 = cps[ci2];
                        let take = (cp2.res_index - cp.res_index) as usize;
                        if take > 0 {
                            self.band_segments.push(Segment {
                                dest: row * w + col,
                                block: bi as u32,
                                src: cp.res_index as usize,
                                len: take,
                            });
                            self.stats.copied += take as u64;
                            self.stats.matches += 1;
                            if !row_matched {
                                self.stats.row_sync.push(row_pre);
                                row_matched = true;
                            }
                            self.bits = Bits::new(d, cp2.pos);
                            let next_col = col + take;
                            let p = next_col & 1;
                            let (next, other) = (cp2.state.next, cp2.state.other);
                            if p == 0 {
                                self.c0 = Chan { wbits: next.0, run: next.1 };
                                self.c1 = Chan { wbits: other.0, run: other.1 };
                            } else {
                                self.c1 = Chan { wbits: next.0, run: next.1 };
                                self.c0 = Chan { wbits: other.0, run: other.1 };
                            }
                            col = next_col;
                            continue;
                        }
                    }
                }
                if self.bits.nbits < 31 {
                    if row_safe {
                        self.bits.refill::<true>(d);
                    } else {
                        self.bits.refill::<false>(d);
                    }
                }
                let edge = col < 2;
                let (raw, used) = match (col & 1, edge) {
                    (0, true) => parse_word::<true>(self.bits.buf, &mut self.c0),
                    (1, true) => parse_word::<true>(self.bits.buf, &mut self.c1),
                    (0, false) => parse_word::<false>(self.bits.buf, &mut self.c0),
                    _ => parse_word::<false>(self.bits.buf, &mut self.c1),
                };
                self.out[row * w + col] = raw;
                self.bits.buf <<= used;
                self.bits.nbits -= used;
                self.stats.fallback += 1;
                if !row_matched && col >= 2 {
                    row_pre = row_pre.saturating_add(1);
                }
                col += 1;
            }
            if !row_matched {
                self.stats.row_sync.push(u32::MAX);
            }
            if (row + 1) % BAND_ROWS == 0 || row + 1 == h {
                band_done(&mut self.out, &self.band_segments, self.band_start, row + 1 - self.band_start);
                self.band_segments.clear();
                self.band_start = row + 1;
            }
            self.row = row + 1;
        }
    }
}

#[cfg(feature = "rayon")]
fn run_worker_chunk(d: &[u8], starts: &[(u64, usize)], step: usize) -> Vec<BlockResult> {
    use rayon::prelude::*;
    starts.par_iter().map(|&(start, n)| block_worker(d, start, n, step)).collect()
}

#[cfg(feature = "rayon")]
struct StreamingTimes {
    total: f64,
    first_workers: f64,
    stitch: f64,
    wait: f64,
    copy: f64,
    copied: u64,
    fallback: u64,
    matches: u64,
}

#[cfg(feature = "rayon")]
#[allow(clippy::too_many_arguments)]
fn run_streaming(
    d: &[u8],
    w: usize,
    h: usize,
    starts: &[(u64, usize)],
    chunk_blocks: usize,
    step: usize,
    worker_threads: usize,
) -> (Vec<i32>, Vec<u16>, StreamingTimes) {
    let chunks: Vec<&[(u64, usize)]> = starts.chunks(chunk_blocks.max(1)).collect();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(worker_threads.max(1)).build().unwrap();
    let t_all = std::time::Instant::now();
    let t = std::time::Instant::now();
    let mut current = Arc::new(pool.install(|| run_worker_chunk(d, chunks[0], step)));
    let first_workers = t.elapsed().as_secs_f64() * 1e3;

    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    let mut stitcher = Stitcher::new(d, w, h);
    let mut t_stitch = 0.0;
    let mut t_wait = 0.0;
    let pool_ref = &pool;

    let (codes, stats, copy) = std::thread::scope(|scope| {
        let mut senders = Vec::new();
        let mut handles = Vec::new();
        for rp in 0..2 {
            for cp in 0..2 {
                let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, usize, usize)>(8);
                senders.push(tx);
                handles.push(scope.spawn(move || {
                    while let Ok((ptr, r0, rows)) = rx.recv() {
                        predict_four_band(ptr, base, w, h, r0, rows, rp, cp);
                    }
                }));
            }
        }

        let (copy_tx, copy_rx) =
            std::sync::mpsc::sync_channel::<(Arc<Vec<BlockResult>>, usize, usize, usize, Vec<Segment>)>(8);
        let pred_senders = senders.clone();
        let copy_handle = scope.spawn(move || {
            let t = std::time::Instant::now();
            while let Ok((blocks, ptr, r0, rows, segs)) = copy_rx.recv() {
                // SAFETY: the stitcher has finished this band and will not write it again.
                let out = unsafe { std::slice::from_raw_parts_mut(ptr as *mut i32, w * h) };
                copy_segments_serial(out, &blocks, &segs);
                for tx in &pred_senders {
                    let _ = tx.send((ptr, r0, rows));
                }
            }
            t.elapsed().as_secs_f64() * 1e3
        });

        for c in 0..chunks.len() {
            let next = if c + 1 < chunks.len() {
                let next_chunk = chunks[c + 1];
                Some(scope.spawn(move || pool_ref.install(|| run_worker_chunk(d, next_chunk, step))))
            } else {
                None
            };

            let mut gcps: Vec<Gcp> = Vec::new();
            for (bi, b) in current.iter().enumerate() {
                for (ci, cp) in b.checkpoints.iter().enumerate() {
                    gcps.push(Gcp { pos: cp.pos, block: bi as u32, cp: ci as u32 });
                }
            }
            gcps.sort_unstable_by_key(|g| g.pos);
            let stop = if c + 1 < chunks.len() { chunks[c + 1][0].0 } else { u64::MAX };

            let t = std::time::Instant::now();
            stitcher.stitch_chunk(d, w, h, current.as_slice(), &gcps, stop, |out, segs, r0, rows| {
                let _ = copy_tx.send((Arc::clone(&current), out.as_ptr() as usize, r0, rows, segs.to_vec()));
            });
            t_stitch += t.elapsed().as_secs_f64() * 1e3;

            if let Some(handle) = next {
                let t = std::time::Instant::now();
                current = Arc::new(handle.join().unwrap());
                t_wait += t.elapsed().as_secs_f64() * 1e3;
            }
        }
        drop(copy_tx);
        let copy = copy_handle.join().unwrap();
        drop(senders);
        for handle in handles {
            handle.join().unwrap();
        }
        (stitcher.out, stitcher.stats, copy)
    });

    let total = t_all.elapsed().as_secs_f64() * 1e3;
    (
        codes,
        out,
        StreamingTimes {
            total,
            first_workers,
            stitch: t_stitch,
            wait: t_wait,
            copy,
            copied: stats.copied,
            fallback: stats.fallback,
            matches: stats.matches,
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Stage 6: zero-copy streaming. Residuals stay in their speculative block buffers; a band
// descriptor (spans plus the small fallback runs) is handed to the four prediction workers.
// Checkpoints are merged online with a min-heap over block frontiers, so there is no global sort
// and a band may take spans from several chunks. Chunks are prefetched and stitched continuously.
// ---------------------------------------------------------------------------------------------

/// One contiguous run of residuals inside a band.
#[derive(Clone, Copy)]
enum SpanKind {
    /// `src` indexes `BandTask.blocks[block].residuals`.
    Block { block: u32, src: u32 },
    /// `src` indexes `BandTask.fallback`.
    Fallback { src: u32 },
}

#[derive(Clone, Copy)]
struct Span {
    /// Band-local destination: `row_in_band * w + column`.
    dest: u32,
    len: u32,
    kind: SpanKind,
}

/// A completed band. Prediction workers read residuals straight from `blocks`; the `Arc`s keep
/// those blocks alive until every worker has consumed the band.
struct BandTask {
    blocks: Vec<Arc<BlockResult>>,
    spans: Vec<Span>,
    fallback: Vec<i32>,
    /// `row_span_start[r]..row_span_start[r + 1]` indexes the spans of row `r`.
    row_span_start: Vec<u32>,
    r0: usize,
    rows: usize,
}

struct BlockEntry {
    block: Arc<BlockResult>,
    next_cp: u32,
}

#[derive(Default)]
struct ZcStats {
    copied: u64,
    fallback: u64,
    matches: u64,
    checked: u64,
    waits: u64,
    row_sync: Vec<u32>,
    aborted: bool,
    abort_row: usize,
}

/// Per-column-chain prediction state. `west`, `nw` and `smooth` carry across residual spans so a
/// row can be assembled from block fragments and fallback runs.
#[derive(Default, Clone, Copy)]
struct RowChain {
    west: i32,
    nw: i32,
    smooth: i32,
}

impl RowChain {
    #[inline(always)]
    fn step(&mut self, raw: i32, north: i32) -> u16 {
        let code = raw >> 2;
        let r = raw.wrapping_add(self.smooth.wrapping_mul(4));
        self.smooth = self.smooth.wrapping_mul(4).wrapping_add(code.wrapping_mul(3)) >> 5;
        self.west = r.wrapping_add(predict(self.west, north, self.nw));
        self.nw = north;
        self.west as u16
    }
}

#[cfg(feature = "rayon")]
fn predict_band_zc(task: &BandTask, base: usize, w: usize, h: usize, rp: usize, cp: usize) {
    let rows = task.rows;
    let zero = vec![0u16; w];
    let mut r = rp;
    while r < rows {
        let row = task.r0 + r;
        let row_base = r * w;
        let north: &[u16] = if row >= 2 {
            // SAFETY: this worker wrote row - 2 for this column parity earlier.
            unsafe { std::slice::from_raw_parts((base as *const u16).add((row - 2) * w), w) }
        } else {
            &zero[..]
        };
        let out = base as *mut u16;
        let np = north.as_ptr();
        let s0 = task.row_span_start[r] as usize;
        let s1 = task.row_span_start[r + 1] as usize;
        let mut chain = RowChain::default();
        for s in &task.spans[s0..s1] {
            let lo = s.dest as usize - row_base;
            let hi = lo + s.len as usize;
            // Columns of this worker's parity only; the other parity belongs to another thread.
            let start = lo + ((cp + 2 - lo % 2) % 2);
            match s.kind {
                SpanKind::Block { block, src } => {
                    let res = task.blocks[block as usize].residuals.as_ptr();
                    let src = src as usize;
                    let mut c = start;
                    while c < hi {
                        let n = i32::from(unsafe { *np.add(c) });
                        let v = chain.step(unsafe { *res.add(src + (c - lo)) }, n);
                        // SAFETY: rows and columns are disjoint between the four workers.
                        unsafe { *out.add(row * w + c) = v };
                        c += 2;
                    }
                }
                SpanKind::Fallback { src } => {
                    let fb = task.fallback.as_ptr();
                    let src = src as usize;
                    let mut c = start;
                    while c < hi {
                        let n = i32::from(unsafe { *np.add(c) });
                        let v = chain.step(unsafe { *fb.add(src + (c - lo)) }, n);
                        // SAFETY: as above.
                        unsafe { *out.add(row * w + c) = v };
                        c += 2;
                    }
                }
            }
        }
        r += 2;
    }
    let _ = h;
}

#[cfg(feature = "rayon")]
fn predict_band_zc_pair(task: &BandTask, base: usize, w: usize, h: usize, rp: usize) {
    let rows = task.rows;
    let mut r = rp;
    while r < rows {
        let row = task.r0 + r;
        let row_base = r * w;
        let s0 = task.row_span_start[r] as usize;
        let s1 = task.row_span_start[r + 1] as usize;
        let mut chains = [RowChain::default(); 2];
        for s in &task.spans[s0..s1] {
            let lo = s.dest as usize - row_base;
            let hi = lo + s.len as usize;
            macro_rules! north {
                ($c:expr) => {
                    if row >= 2 {
                        // SAFETY: this worker wrote row - 2 earlier.
                        unsafe { i32::from(*(base as *const u16).add((row - 2) * w + $c)) }
                    } else {
                        0
                    }
                };
            }
            macro_rules! span {
                ($get:expr) => {{
                    let get = $get;
                    let mut c = lo;
                    while c + 1 < hi {
                        let i0 = c & 1;
                        let v0 = chains[i0].step(get(c), north!(c));
                        let v1 = chains[1 - i0].step(get(c + 1), north!(c + 1));
                        // SAFETY: this worker only writes rows of its own parity.
                        unsafe {
                            *(base as *mut u16).add(row * w + c) = v0;
                            *(base as *mut u16).add(row * w + c + 1) = v1;
                        }
                        c += 2;
                    }
                    if c < hi {
                        let i = c & 1;
                        let v = chains[i].step(get(c), north!(c));
                        // SAFETY: as above.
                        unsafe { *(base as *mut u16).add(row * w + c) = v };
                    }
                }};
            }
            match s.kind {
                SpanKind::Block { block, src } => {
                    let res = &task.blocks[block as usize].residuals;
                    span!(|c: usize| res[src as usize + (c - lo)]);
                }
                SpanKind::Fallback { src } => {
                    span!(|c: usize| task.fallback[src as usize + (c - lo)]);
                }
            }
        }
        r += 2;
    }
    let _ = (w, h);
}

#[cfg(target_os = "macos")]
fn qos_utility() {
    if std::env::var_os("OLY_ZC_NOQOS").is_some() {
        return;
    }
    // QOS_CLASS_UTILITY (0x11) by default; OLY_ZC_QOS=background (0x09) pushes speculation to
    // the efficiency cores so the serial stitcher keeps the performance cores.
    let class = match std::env::var("OLY_ZC_QOS").as_deref() {
        Ok("background") => 0x09u32,
        _ => 0x11,
    };
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, requested_delta: i32) -> i32;
    }
    unsafe {
        pthread_set_qos_class_self_np(class, 0);
    }
}

#[cfg(not(target_os = "macos"))]
fn qos_utility() {}

struct ZcStitcher<'a> {
    d: &'a [u8],
    bits: Bits,
    c0: Chan,
    c1: Chan,
    row: usize,
    /// Bit position at the end of the newest received chunk.
    horizon: u64,
    /// Min-heap over each live block's next unconsumed checkpoint.
    heap: BinaryHeap<Reverse<(u64, u32)>>,
    /// Cached position of the heap top (`u64::MAX` when empty), so the per-symbol loop only
    /// compares against one scalar.
    frontier: u64,
    store: Vec<Option<BlockEntry>>,
    pred: Vec<SyncSender<Arc<BandTask>>>,
    stats: ZcStats,
    band_start: usize,
    band_spans: Vec<Span>,
    band_fallback: Vec<i32>,
    band_blocks: Vec<Arc<BlockResult>>,
    fb_run: Option<(usize, u32)>,
    fb_len: usize,
    min_rows: usize,
    abort_coverage: f64,
    aborted: bool,
}

impl<'a> ZcStitcher<'a> {
    fn new(d: &'a [u8], w: usize, pred: Vec<SyncSender<Arc<BandTask>>>, min_rows: usize, abort_coverage: f64) -> Self {
        ZcStitcher {
            d,
            bits: Bits::new(d, 0),
            c0: Chan::default(),
            c1: Chan::default(),
            row: 0,
            horizon: 0,
            heap: BinaryHeap::new(),
            frontier: u64::MAX,
            store: Vec::new(),
            pred,
            stats: ZcStats::default(),
            band_start: 0,
            band_spans: Vec::new(),
            band_fallback: Vec::with_capacity(BAND_ROWS * w),
            band_blocks: Vec::new(),
            fb_run: None,
            fb_len: 0,
            min_rows,
            abort_coverage,
            aborted: false,
        }
    }

    /// Append a fallback residual to the current band. The buffer is sized for a whole band, so
    /// there is no reallocation and no per-symbol capacity check in the hot loop.
    #[inline(always)]
    fn push_fb(&mut self, raw: i32) {
        debug_assert!(self.fb_len < self.band_fallback.capacity());
        // SAFETY: the capacity is `BAND_ROWS * w`, and a band never holds more symbols.
        unsafe { *self.band_fallback.as_mut_ptr().add(self.fb_len) = raw };
        self.fb_len += 1;
    }

    /// Register a finished chunk. Its checkpoint frontier joins the online merge; its residuals are
    /// kept alive until every band that references them has been predicted.
    fn add_chunk(&mut self, blocks: Vec<Arc<BlockResult>>, end_bit: u64) {
        for block in blocks {
            let slot = self.store.len() as u32;
            let first = block.checkpoints.first().map(|c| c.pos);
            self.store.push(Some(BlockEntry { block, next_cp: 0 }));
            if let Some(pos) = first {
                self.heap.push(Reverse((pos, slot)));
            } else {
                self.store[slot as usize] = None;
            }
        }
        self.frontier = self.heap.peek().map_or(u64::MAX, |r| (r.0).0);
        self.horizon = self.horizon.max(end_bit);
    }

    /// Advance a block's checkpoint cursor and re-insert its next frontier entry.
    fn advance_slot(&mut self, slot: u32) {
        let mut next_pos = None;
        let mut done = false;
        {
            let entry = self.store[slot as usize].as_mut().unwrap();
            entry.next_cp += 1;
            let next = entry.next_cp as usize;
            if next < entry.block.checkpoints.len() {
                next_pos = Some(entry.block.checkpoints[next].pos);
            } else {
                done = true;
            }
        }
        if let Some(pos) = next_pos {
            self.heap.push(Reverse((pos, slot)));
        }
        if done {
            self.store[slot as usize] = None;
        }
        self.frontier = self.heap.peek().map_or(u64::MAX, |r| (r.0).0);
    }

    /// Drop frontier entries strictly before `pos` (they can no longer match).
    fn discard_before(&mut self, pos: u64) {
        while self.frontier < pos {
            let Reverse((_, slot)) = self.heap.pop().unwrap();
            self.advance_slot(slot);
        }
    }

    fn flush_fallback(&mut self) {
        if let Some((start, dest)) = self.fb_run.take() {
            let len = (self.fb_len - start) as u32;
            self.band_spans.push(Span { dest, len, kind: SpanKind::Fallback { src: start as u32 } });
        }
    }

    fn local_block(&mut self, block: &Arc<BlockResult>) -> u32 {
        for (i, b) in self.band_blocks.iter().enumerate() {
            if Arc::ptr_eq(b, block) {
                return i as u32;
            }
        }
        self.band_blocks.push(Arc::clone(block));
        (self.band_blocks.len() - 1) as u32
    }

    fn emit_band(&mut self, w: usize, r0: usize, rows: usize) {
        self.flush_fallback();
        if self.band_spans.is_empty() {
            self.band_start = r0 + rows;
            return;
        }
        let mut row_span_start = vec![u32::MAX; rows + 1];
        row_span_start[rows] = self.band_spans.len() as u32;
        for (i, s) in self.band_spans.iter().enumerate() {
            let r = s.dest as usize / w;
            if r < rows && row_span_start[r] == u32::MAX {
                row_span_start[r] = i as u32;
            }
        }
        for r in (0..rows).rev() {
            if row_span_start[r] == u32::MAX {
                row_span_start[r] = row_span_start[r + 1];
            }
        }
        // SAFETY: all `fb_len` entries were written by `push_fb`; the rest stays uninitialised.
        unsafe { self.band_fallback.set_len(self.fb_len) };
        let fallback = self.band_fallback[..].to_vec();
        let task = Arc::new(BandTask {
            blocks: std::mem::take(&mut self.band_blocks),
            spans: std::mem::take(&mut self.band_spans),
            fallback,
            row_span_start,
            r0,
            rows,
        });
        unsafe { self.band_fallback.set_len(0) };
        self.fb_len = 0;
        for tx in &self.pred {
            let _ = tx.send(Arc::clone(&task));
        }
        self.band_start = r0 + rows;
    }

    /// Decode/stitch as far as the received chunks allow. Returns when `row == h` or when the
    /// horizon is reached and `more` chunks are still to come. Bands may cross chunk boundaries.
    fn stitch(&mut self, w: usize, h: usize, more: bool) {
        while self.row < h {
            let row = self.row;
            let row_start = self.bits.pos();
            if more && row_start >= self.horizon {
                self.discard_before(row_start);
                if self.frontier == u64::MAX {
                    self.stats.waits += 1;
                    break;
                }
            }
            let row_safe = row_start + 31 * w as u64 + 128 <= 8 * self.d.len() as u64;
            let band_row = row - self.band_start;
            let mut row_pre = 0u32;
            let mut row_matched = false;
            let mut col = 0;

            // The two EDGE columns are always decoded sequentially and never speculative.
            while col < 2.min(w) {
                if self.bits.nbits < 31 {
                    if row_safe {
                        self.bits.refill::<true>(self.d);
                    } else {
                        self.bits.refill::<false>(self.d);
                    }
                }
                let (raw, used) = if col == 0 {
                    parse_word::<true>(self.bits.buf, &mut self.c0)
                } else {
                    parse_word::<true>(self.bits.buf, &mut self.c1)
                };
                if self.fb_run.is_none() {
                    self.fb_run = Some((self.fb_len, (band_row * w + col) as u32));
                }
                self.push_fb(raw);
                self.bits.buf <<= used;
                self.bits.nbits -= used;
                self.stats.fallback += 1;
                col += 1;
            }

            while col < w {
                let pos = self.bits.pos();
                if pos >= self.frontier {
                    if pos > self.frontier {
                        self.discard_before(pos);
                    }
                    let mut found = None;
                    while self.frontier == pos {
                        let Reverse((_, slot)) = self.heap.pop().unwrap();
                        let (state, res_index, ci2, take) = {
                            let entry = self.store[slot as usize].as_ref().unwrap();
                            let cps = &entry.block.checkpoints;
                            let ci = entry.next_cp as usize;
                            let cp = cps[ci];
                            let state = cp.state;
                            let remaining = w - col;
                            let mut ci2 = ci;
                            while ci2 + 1 < cps.len() {
                                let step = (cps[ci2 + 1].res_index - cp.res_index) as usize;
                                if step <= remaining {
                                    ci2 += 1;
                                } else {
                                    break;
                                }
                            }
                            let take = (cps[ci2].res_index - cp.res_index) as usize;
                            (state, cp.res_index, ci2, take)
                        };
                        self.stats.checked += 1;
                        if state == canon_spec([self.c0.wbits, self.c1.wbits], [self.c0.run, self.c1.run], col & 1)
                            && take > 0
                        {
                            found = Some((slot, ci2, res_index, take));
                            break;
                        }
                        self.advance_slot(slot);
                    }
                    if let Some((slot, ci2, res_index, take)) = found {
                        let cp2 = {
                            let entry = self.store[slot as usize].as_ref().unwrap();
                            entry.block.checkpoints[ci2]
                        };
                        let block = Arc::clone(&self.store[slot as usize].as_ref().unwrap().block);
                        let local = self.local_block(&block);
                        self.flush_fallback();
                        self.band_spans.push(Span {
                            dest: (band_row * w + col) as u32,
                            len: take as u32,
                            kind: SpanKind::Block { block: local, src: res_index },
                        });
                        self.stats.copied += take as u64;
                        self.stats.matches += 1;
                        if !row_matched {
                            self.stats.row_sync.push(row_pre);
                            row_matched = true;
                        }
                        self.bits = Bits::new(self.d, cp2.pos);
                        let next_col = col + take;
                        let p = next_col & 1;
                        let (next, other) = (cp2.state.next, cp2.state.other);
                        if p == 0 {
                            self.c0 = Chan { wbits: next.0, run: next.1 };
                            self.c1 = Chan { wbits: other.0, run: other.1 };
                        } else {
                            self.c1 = Chan { wbits: next.0, run: next.1 };
                            self.c0 = Chan { wbits: other.0, run: other.1 };
                        }
                        // Consume the checkpoints this segment covered.
                        {
                            let entry = self.store[slot as usize].as_mut().unwrap();
                            entry.next_cp = ci2 as u32;
                        }
                        self.advance_slot(slot);
                        col = next_col;
                        continue;
                    }
                }
                if self.bits.nbits < 31 {
                    if row_safe {
                        self.bits.refill::<true>(self.d);
                    } else {
                        self.bits.refill::<false>(self.d);
                    }
                }
                let (raw, used) = if col & 1 == 0 {
                    parse_word::<false>(self.bits.buf, &mut self.c0)
                } else {
                    parse_word::<false>(self.bits.buf, &mut self.c1)
                };
                if self.fb_run.is_none() {
                    self.fb_run = Some((self.fb_len, (band_row * w + col) as u32));
                }
                self.push_fb(raw);
                self.bits.buf <<= used;
                self.bits.nbits -= used;
                self.stats.fallback += 1;
                if !row_matched {
                    row_pre = row_pre.saturating_add(1);
                }
                col += 1;
            }
            self.flush_fallback();
            if !row_matched {
                self.stats.row_sync.push(u32::MAX);
            }
            if (row + 1) % BAND_ROWS == 0 || row + 1 == h {
                let rows = row + 1 - self.band_start;
                self.emit_band(w, self.band_start, rows);
            }
            self.row = row + 1;
            if self.abort_coverage > 0.0
                && self.row < h
                && self.row >= self.min_rows
                && self.row % BAND_ROWS == 0
                && self.band_start == self.row
            {
                let denom = (self.stats.copied + self.stats.fallback).saturating_sub(2 * self.row as u64);
                if denom > 0 && (self.stats.copied as f64) < self.abort_coverage * denom as f64 {
                    self.aborted = true;
                    self.stats.aborted = true;
                    self.stats.abort_row = self.row;
                    break;
                }
            }
        }
    }

    fn finish(&mut self, w: usize, h: usize) {
        // All chunks are in; run to the end (no more waits).
        self.stitch(w, h, false);
        if self.band_start < h {
            let rows = h - self.band_start;
            self.emit_band(w, self.band_start, rows);
        }
    }
}

#[cfg(feature = "rayon")]
struct Chunk {
    blocks: Vec<Arc<BlockResult>>,
    /// End bit position of this chunk's block range.
    end_bit: u64,
}

#[cfg(feature = "rayon")]
fn run_chunk(
    d: &[u8],
    starts: &[(u64, usize)],
    block_bytes: usize,
    base_id: usize,
    step: usize,
    pool: &rayon::ThreadPool,
) -> Chunk {
    let blocks: Vec<Arc<BlockResult>> = pool.install(|| {
        use rayon::prelude::*;
        starts.par_iter().map(|&(start, n)| Arc::new(block_worker(d, start, n, step))).collect()
    });
    let end_byte = ((base_id + starts.len()) * block_bytes).min(d.len());
    Chunk { blocks, end_bit: end_byte as u64 * 8 }
}

#[cfg(feature = "rayon")]
struct ZcTimes {
    total: f64,
    first_workers: f64,
    stitch: f64,
    wait: f64,
    pred_cpu: f64,
}

#[cfg(feature = "rayon")]
#[allow(clippy::too_many_arguments)]
fn run_streaming_zc(
    d: &[u8],
    w: usize,
    h: usize,
    starts: &[(u64, usize)],
    block_bytes: usize,
    chunk_blocks: usize,
    step: usize,
    worker_threads: usize,
    prefetch: usize,
    pred_threads: usize,
    predict_output: bool,
    first_chunk: usize,
    abort_coverage: f64,
    min_rows: usize,
) -> (Vec<u16>, ZcStats, ZcTimes) {
    use std::collections::VecDeque;

    let chunk_blocks = chunk_blocks.max(1);
    let first = if first_chunk == 0 { chunk_blocks } else { first_chunk.max(1) };
    let mut chunks: Vec<(usize, &[(u64, usize)])> = Vec::new();
    let mut at = 0usize;
    while at < starts.len() {
        let size = if chunks.is_empty() { first } else { chunk_blocks }.min(starts.len() - at);
        chunks.push((at, &starts[at..at + size]));
        at += size;
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_threads.max(1))
        .start_handler(|_| qos_utility())
        .build()
        .unwrap();
    let mut out = vec![0u16; w * h];
    let base = out.as_mut_ptr() as usize;
    let t_all = std::time::Instant::now();
    let mut t_stitch = 0.0;
    let mut t_wait = 0.0;
    let mut first_workers = 0.0;

    let (stats, pred_cpu, resume) = std::thread::scope(|scope| {
        let mut pred_senders = Vec::new();
        let mut pred_handles = Vec::new();
        if pred_threads >= 4 {
            for rp in 0..2 {
                for cp in 0..2 {
                    let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<BandTask>>(8);
                    pred_senders.push(tx);
                    pred_handles.push(scope.spawn(move || {
                        if std::env::var("OLY_ZC_PRED_QOS").as_deref() != Ok("default") {
                            qos_utility();
                        }
                        let mut busy = 0.0;
                        while let Ok(task) = rx.recv() {
                            if predict_output {
                                let t = std::time::Instant::now();
                                predict_band_zc(&task, base, w, h, rp, cp);
                                busy += t.elapsed().as_secs_f64() * 1e3;
                            }
                        }
                        busy
                    }));
                }
            }
        } else {
            for rp in 0..2 {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<BandTask>>(8);
                pred_senders.push(tx);
                pred_handles.push(scope.spawn(move || {
                    if std::env::var("OLY_ZC_PRED_QOS").as_deref() != Ok("default") {
                        qos_utility();
                    }
                    let mut busy = 0.0;
                    while let Ok(task) = rx.recv() {
                        if predict_output {
                            let t = std::time::Instant::now();
                            predict_band_zc_pair(&task, base, w, h, rp);
                            busy += t.elapsed().as_secs_f64() * 1e3;
                        }
                    }
                    busy
                }));
            }
        }
        let mut stitcher = ZcStitcher::new(d, w, pred_senders, min_rows, abort_coverage);

        let pool_ref = &pool;
        let mut queue: VecDeque<_> = VecDeque::new();
        let mut next = 0usize;
        let spawn = |ci: usize| {
            let (base_id, chunk) = chunks[ci];
            scope.spawn(move || run_chunk(d, chunk, block_bytes, base_id, step, pool_ref))
        };
        let depth = prefetch.max(1);
        while next < chunks.len() && queue.len() < depth {
            queue.push_back(spawn(next));
            next += 1;
        }
        let t_first = std::time::Instant::now();
        for ci in 0..chunks.len() {
            let handle = queue.pop_front().unwrap();
            let t = std::time::Instant::now();
            let chunk = handle.join().unwrap();
            if ci == 0 {
                first_workers = t_first.elapsed().as_secs_f64() * 1e3;
            } else {
                t_wait += t.elapsed().as_secs_f64() * 1e3;
            }
            stitcher.add_chunk(chunk.blocks, chunk.end_bit);
            if next < chunks.len() {
                queue.push_back(spawn(next));
                next += 1;
            }
            let more = ci + 1 < chunks.len();
            let t = std::time::Instant::now();
            stitcher.stitch(w, h, more);
            t_stitch += t.elapsed().as_secs_f64() * 1e3;
            if stitcher.aborted {
                break;
            }
        }
        // A speculative abort hands the remaining rows to the sequential decoder from the exact
        // bit position and channel state; only one in-flight chunk is normally left to drain.
        while let Some(handle) = queue.pop_front() {
            let _ = handle.join();
        }
        let resume = if stitcher.aborted {
            Some((stitcher.row, stitcher.bits.pos(), stitcher.c0, stitcher.c1))
        } else {
            let t = std::time::Instant::now();
            stitcher.finish(w, h);
            t_stitch += t.elapsed().as_secs_f64() * 1e3;
            None
        };
        let stats = std::mem::take(&mut stitcher.stats);
        drop(stitcher);
        let mut pred_cpu = 0.0;
        for handle in pred_handles {
            pred_cpu += handle.join().unwrap();
        }
        (stats, pred_cpu, resume)
    });

    if let Some((row, pos, c0, c1)) = resume {
        reservoir_resume(d, &mut out, w, h, row, pos, c0, c1);
    }
    let total = t_all.elapsed().as_secs_f64() * 1e3;
    (out, stats, ZcTimes { total, first_workers, stitch: t_stitch, wait: t_wait, pred_cpu })
}

/// xorshift64*; deterministic so a run can be repeated.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn self_sync() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let per_row: u64 = std::env::var("OLY_SELF_SYNC_PER_ROW").map(|v| v.parse().unwrap()).unwrap_or(3);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    let mut boundary_correct = Category::default();
    let mut boundary_canonical = Category::default();
    let mut boundary_default = Category::default();
    let mut boundary_default_both = Category::default();
    let mut boundary_random = Category::default();
    let mut arbitrary_default = Category::default();
    let mut arbitrary_edge = Category::default();
    let mut arbitrary_canonical_zero = Category::default();
    let mut arbitrary_canonical_edge = Category::default();
    let mut arbitrary_random = Category::default();

    let mut bits = Bits::new(&body, 0);
    let mut c0 = Chan::default();
    let mut c1 = Chan::default();
    for _row in 0..h {
        let mut entries: Vec<(u64, State)> = Vec::with_capacity(w);
        for col in 0..w {
            if col >= 2 {
                entries.push((bits.pos(), state_of(&c0, &c1, col & 1)));
            }
            if bits.nbits < 31 {
                bits.refill::<false>(&body);
            }
            let edge = col < 2;
            let (_, used) = match (col & 1, edge) {
                (0, true) => parse_word::<true>(bits.buf, &mut c0),
                (1, true) => parse_word::<true>(bits.buf, &mut c1),
                (0, false) => parse_word::<false>(bits.buf, &mut c0),
                _ => parse_word::<false>(bits.buf, &mut c1),
            };
            bits.buf <<= used;
            bits.nbits -= used;
        }
        let row_end = bits.pos();
        if entries.len() < 2 {
            continue;
        }
        let trace: HashMap<u64, State> = entries.iter().copied().collect();
        let min_pos = entries[0].0;
        let span = row_end.saturating_sub(min_pos);
        if span == 0 {
            continue;
        }
        let max_steps = 4 * w;
        for _ in 0..per_row {
            let pick = entries[rng.below(entries.len() as u64) as usize];
            boundary_correct.add(try_sync(&body, pick.0, pick.1, &trace, row_end, max_steps));
            boundary_canonical.add(try_sync_canon(&body, pick.0, canon_of(&pick.1), &trace, row_end, max_steps));
            boundary_default.add(try_sync(
                &body,
                pick.0,
                State { wbits: [0, 0], run: [0, 0], parity: pick.1.parity },
                &trace,
                row_end,
                max_steps,
            ));
            let rand_state = State {
                wbits: [rng.below(16) as u32, rng.below(16) as u32],
                run: [rng.below(4) as i32, rng.below(4) as i32],
                parity: rng.below(2) as usize,
            };
            boundary_default_both.add(try_both(&body, pick.0, [0, 0], [0, 0], &trace, row_end, max_steps));
            boundary_random.add(try_sync(&body, pick.0, rand_state, &trace, row_end, max_steps));

            let start = min_pos + rng.below(span);
            arbitrary_default.add(try_both(&body, start, [0, 0], [0, 0], &trace, row_end, max_steps));
            arbitrary_edge.add(try_both(&body, start, [4, 4], [0, 0], &trace, row_end, max_steps));
            arbitrary_canonical_zero.add(try_sync_canon(
                &body,
                start,
                Canon { next: (0, 0), other: (0, 0) },
                &trace,
                row_end,
                max_steps,
            ));
            arbitrary_canonical_edge.add(try_sync_canon(
                &body,
                start,
                Canon { next: (4, 0), other: (4, 0) },
                &trace,
                row_end,
                max_steps,
            ));
            let rand_state = State {
                wbits: [rng.below(16) as u32, rng.below(16) as u32],
                run: [rng.below(4) as i32, rng.below(4) as i32],
                parity: 0,
            };
            arbitrary_random.add(try_both(&body, start, rand_state.wbits, rand_state.run, &trace, row_end, max_steps));
        }
    }

    println!("file {w}x{h}, {per_row} samples per row");
    boundary_correct.report("boundary/correct");
    boundary_canonical.report("boundary/canonical");
    boundary_default.report("boundary/default");
    boundary_default_both.report("boundary/default-both");
    boundary_random.report("boundary/random");
    arbitrary_default.report("arbitrary/default");
    arbitrary_edge.report("arbitrary/edge-width");
    arbitrary_canonical_zero.report("arbitrary/canon-zero");
    arbitrary_canonical_edge.report("arbitrary/canon-edge");
    arbitrary_random.report("arbitrary/random");
}

// ---------------------------------------------------------------------------------------------
// Stage 2 prototype: block workers + sequential checkpoint stitching.
// ---------------------------------------------------------------------------------------------

/// A checkpoint at a speculative symbol boundary. `state` is parity-free.
#[derive(Clone, Copy)]
struct Checkpoint {
    pos: u64,
    state: Canon,
    res_index: u32,
}

struct BlockResult {
    residuals: Vec<i32>,
    checkpoints: Vec<Checkpoint>,
}

fn block_worker(d: &[u8], start_bit: u64, symbols: usize, step: usize) -> BlockResult {
    let safe = start_bit + 31 * symbols as u64 + 128 <= 8 * d.len() as u64;
    let mut bits = Bits::new(d, start_bit);
    let mut c0 = Chan { wbits: 4, run: 0 };
    let mut c1 = Chan { wbits: 4, run: 0 };
    let mut parity = 0usize;
    let mut residuals = Vec::with_capacity(symbols);
    let mut checkpoints = Vec::with_capacity(symbols / step + 2);
    for i in 0..symbols {
        if i % step == 0 {
            checkpoints.push(Checkpoint {
                pos: bits.pos(),
                state: canon_spec([c0.wbits, c1.wbits], [c0.run, c1.run], parity),
                res_index: residuals.len() as u32,
            });
        }
        if bits.nbits < 31 {
            if safe {
                bits.refill::<true>(d);
            } else {
                bits.refill::<false>(d);
            }
        }
        let (raw, used) =
            if parity == 0 { parse_word::<false>(bits.buf, &mut c0) } else { parse_word::<false>(bits.buf, &mut c1) };
        residuals.push(raw);
        bits.buf <<= used;
        bits.nbits -= used;
        parity ^= 1;
    }
    let last = Checkpoint {
        pos: bits.pos(),
        state: canon_spec([c0.wbits, c1.wbits], [c0.run, c1.run], parity),
        res_index: residuals.len() as u32,
    };
    if checkpoints.last().map(|c| c.res_index) != Some(last.res_index) {
        checkpoints.push(last);
    }
    BlockResult { residuals, checkpoints }
}

#[derive(Default)]
struct StitchStats {
    copied: u64,
    fallback: u64,
    matches: u64,
    checked: u64,
    /// Non-edge fallback symbols before the first copied segment of each row; u32::MAX if none.
    row_sync: Vec<u32>,
}

fn band_reservoir(d: &[u8], codes: &mut [i32], w: usize, h: usize) {
    let mut ent = Entropy { body: d, pos: 0, limit: bit_limit(d), ch: [Chan::default(); 2] };
    let mut r0 = 0;
    while r0 < h {
        let rows = BAND_ROWS.min(h - r0);
        ent.band(&mut codes[r0 * w..(r0 + rows) * w], w, rows).unwrap();
        r0 += rows;
    }
}

/// Continue the sequential (production) entropy decoder from an exact row boundary and state.
/// Used when the adaptive probe aborts speculating: rows before `start_row` already hold the
/// predicted samples, so only the remainder is decoded here. Entropy and prediction are pipelined
/// band by band, as in the production decoder.
#[allow(clippy::too_many_arguments)]
fn reservoir_resume(d: &[u8], out: &mut [u16], w: usize, h: usize, start_row: usize, pos: u64, c0: Chan, c1: Chan) {
    use std::sync::mpsc::sync_channel;
    let base = out.as_mut_ptr() as usize;
    let (tx, rx) = sync_channel::<(usize, usize, Vec<i32>)>(4);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut ent = Entropy { body: d, pos, limit: bit_limit(d), ch: [c0, c1] };
            let mut r0 = start_row;
            while r0 < h {
                let rows = BAND_ROWS.min(h - r0);
                let mut codes = vec![0i32; rows * w];
                ent.band(&mut codes, w, rows).unwrap();
                if tx.send((r0, rows, codes)).is_err() {
                    break;
                }
                r0 += rows;
            }
        });
        let zero = vec![0u16; w];
        while let Ok((r0, rows, codes)) = rx.recv() {
            // SAFETY: the decoder thread never touches the sample buffer; only this thread writes it.
            let out = unsafe { std::slice::from_raw_parts_mut(base as *mut u16, w * h) };
            predict_band(out, &zero, w, r0, rows, &codes);
        }
    });
}

fn predict_codes(codes: &[i32], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    let zero = vec![0u16; w];
    let mut r0 = 0;
    while r0 < h {
        let rows = BAND_ROWS.min(h - r0);
        predict_band(&mut out, &zero, w, r0, rows, &codes[r0 * w..(r0 + rows) * w]);
        r0 += rows;
    }
    out
}

/// One entry of the global, position-sorted checkpoint list.
#[derive(Clone, Copy)]
struct Gcp {
    pos: u64,
    block: u32,
    cp: u32,
}

#[derive(Clone, Copy)]
struct Segment {
    dest: usize,
    block: u32,
    src: usize,
    len: usize,
}

fn copy_segments_serial(out: &mut [i32], blocks: &[BlockResult], segments: &[Segment]) {
    for s in segments {
        out[s.dest..s.dest + s.len].copy_from_slice(&blocks[s.block as usize].residuals[s.src..s.src + s.len]);
    }
}

#[cfg(feature = "rayon")]
fn copy_segments(out: &mut [i32], blocks: &[BlockResult], segments: &[Segment]) {
    use rayon::prelude::*;
    let base = out.as_mut_ptr() as usize;
    segments.par_iter().for_each(|s| unsafe {
        let dst = (base as *mut i32).add(s.dest);
        let src = blocks[s.block as usize].residuals.as_ptr().add(s.src);
        std::ptr::copy_nonoverlapping(src, dst, s.len);
    });
}

fn stitch_core<F: FnMut(&mut [i32], &[Segment], usize, usize)>(
    d: &[u8],
    w: usize,
    h: usize,
    blocks: &[BlockResult],
    gcps: &[Gcp],
    stop_bit: u64,
    mut band_done: F,
) -> (Vec<i32>, StitchStats) {
    let mut cursor = 0usize;
    let mut band_segments: Vec<Segment> = Vec::new();
    let mut band_start = 0usize;
    let mut out = vec![0i32; w * h];
    let mut stats = StitchStats::default();
    let mut bits = Bits::new(d, 0);
    let mut c0 = Chan::default();
    let mut c1 = Chan::default();

    for row in 0..h {
        let row_start = bits.pos();
        if row_start > stop_bit {
            break;
        }
        let row_safe = row_start + 31 * w as u64 + 128 <= 8 * d.len() as u64;
        let mut row_pre = 0u32;
        let mut row_matched = false;
        let mut col = 0;
        while col < w {
            if col >= 2 {
                let pos = bits.pos();
                while cursor < gcps.len() && gcps[cursor].pos < pos {
                    cursor += 1;
                }
                let mut k = cursor;
                let mut found = None;
                while k < gcps.len() && gcps[k].pos == pos {
                    stats.checked += 1;
                    let g = gcps[k];
                    let cps = &blocks[g.block as usize].checkpoints;
                    let cp = cps[g.cp as usize];
                    if cp.state == canon_spec([c0.wbits, c1.wbits], [c0.run, c1.run], col & 1) {
                        found = Some((g.block as usize, g.cp as usize));
                        break;
                    }
                    k += 1;
                }
                if found.is_none() {
                    cursor = k;
                }
                if let Some((bi, ci)) = found {
                    let cps = &blocks[bi].checkpoints;
                    let cp = cps[ci];
                    let remaining = w - col;
                    let mut ci2 = ci;
                    while ci2 + 1 < cps.len() {
                        let take = (cps[ci2 + 1].res_index - cp.res_index) as usize;
                        if take <= remaining {
                            ci2 += 1;
                        } else {
                            break;
                        }
                    }
                    let cp2 = cps[ci2];
                    let take = (cp2.res_index - cp.res_index) as usize;
                    if take > 0 {
                        band_segments.push(Segment {
                            dest: row * w + col,
                            block: bi as u32,
                            src: cp.res_index as usize,
                            len: take,
                        });
                        stats.copied += take as u64;
                        stats.matches += 1;
                        if !row_matched {
                            stats.row_sync.push(row_pre);
                            row_matched = true;
                        }
                        bits = Bits::new(d, cp2.pos);
                        let next_col = col + take;
                        let p = next_col & 1;
                        let (next, other) = (cp2.state.next, cp2.state.other);
                        if p == 0 {
                            c0 = Chan { wbits: next.0, run: next.1 };
                            c1 = Chan { wbits: other.0, run: other.1 };
                        } else {
                            c1 = Chan { wbits: next.0, run: next.1 };
                            c0 = Chan { wbits: other.0, run: other.1 };
                        }
                        col = next_col;
                        continue;
                    }
                }
            }
            if bits.nbits < 31 {
                if row_safe {
                    bits.refill::<true>(d);
                } else {
                    bits.refill::<false>(d);
                }
            }
            let edge = col < 2;
            let (raw, used) = match (col & 1, edge) {
                (0, true) => parse_word::<true>(bits.buf, &mut c0),
                (1, true) => parse_word::<true>(bits.buf, &mut c1),
                (0, false) => parse_word::<false>(bits.buf, &mut c0),
                _ => parse_word::<false>(bits.buf, &mut c1),
            };
            out[row * w + col] = raw;
            bits.buf <<= used;
            bits.nbits -= used;
            stats.fallback += 1;
            if !row_matched && col >= 2 {
                row_pre = row_pre.saturating_add(1);
            }
            col += 1;
        }
        if !row_matched {
            stats.row_sync.push(u32::MAX);
        }
        if (row + 1) % BAND_ROWS == 0 || row + 1 == h {
            band_done(&mut out, &band_segments, band_start, row + 1 - band_start);
            band_segments.clear();
            band_start = row + 1;
        }
    }
    (out, stats)
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn edge_row_lengths() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();

    let mut ent = Entropy { body: &body, pos: 0, limit: bit_limit(&body), ch: [Chan::default(); 2] };
    let mut codes = vec![0i32; w];
    let mut starts = Vec::with_capacity(h + 1);
    starts.push(0u64);
    for r in 0..h {
        ent.band(&mut codes, w, 1).unwrap_or_else(|_| panic!("row {r} exhausted"));
        starts.push(ent.pos);
    }
    let lens: Vec<i64> = starts.windows(2).map(|p| (p[1] - p[0]) as i64).collect();

    let report = |name: &str, pred: &dyn Fn(usize) -> i64| {
        let mut errs: Vec<i64> = Vec::with_capacity(h);
        for r in 4..lens.len() {
            let err = lens[r] - pred(r);
            errs.push(err.abs());
        }
        errs.sort_unstable();
        let mean = errs.iter().map(|&e| e as f64).sum::<f64>() / errs.len() as f64;
        let pick = |q: f64| errs[((errs.len() - 1) as f64 * q) as usize];
        let within = |n: i64| 100.0 * errs.iter().filter(|&&e| e <= n).count() as f64 / errs.len() as f64;
        println!(
            "{name:<18} mean {:>8.1} median {:>6} p95 {:>7}  <=8 {:5.1}%  <=32 {:5.1}%  <=128 {:5.1}%  <=512 {:5.1}%",
            mean,
            pick(0.5),
            pick(0.95),
            within(8),
            within(32),
            within(128),
            within(512)
        );
    };
    report("previous", &|r| lens[r - 1]);
    report("same parity", &|r| lens[r - 2]);
    report("avg2", &|r| (lens[r - 1] + lens[r - 2]) / 2);
    report("avg4", &|r| (lens[r - 1] + lens[r - 2] + lens[r - 3] + lens[r - 4]) / 4);
    report("last+parity", &|r| (2 * lens[r - 1] + lens[r - 2]) / 3);

    let mut lens_sorted = lens.clone();
    lens_sorted.sort_unstable();
    println!(
        "row bits: mean {:.0} median {} p5 {} p95 {} min {} max {}",
        lens.iter().sum::<i64>() as f64 / lens.len() as f64,
        lens_sorted[lens_sorted.len() / 2],
        lens_sorted[lens_sorted.len() / 20],
        lens_sorted[lens_sorted.len() * 19 / 20],
        lens_sorted[0],
        lens_sorted[lens_sorted.len() - 1]
    );
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn production_speculative_matches_reservoir() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let mut spec = vec![0u16; w * h];
    let mut refr = vec![0u16; w * h];
    let t = std::time::Instant::now();
    let a = super::decode(&body, &mut spec, w, h, true);
    let ta = t.elapsed().as_secs_f64() * 1e3;
    let t = std::time::Instant::now();
    let b = super::decode(&body, &mut refr, w, h, false);
    let tb = t.elapsed().as_secs_f64() * 1e3;
    println!("production: parallel {ta:.2} ms, sequential {tb:.2} ms");
    match (&a, &b) {
        (Ok(()), Ok(())) => {
            if spec != refr {
                let i = spec.iter().zip(&refr).position(|(x, y)| x != y).unwrap();
                panic!("speculative output differs first at ({}, {}): {} vs {}", i % w, i / w, spec[i], refr[i]);
            }
        }
        (Err(x), Err(y)) => assert_eq!(x.kind(), y.kind(), "error kinds differ"),
        _ => panic!("one decoder succeeded and the other failed: {a:?} / {b:?}"),
    }
    println!("production speculative == reservoir (parallel threads {})", flashraw_core::par::threads());
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn production_differential_fuzz() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let iters: usize = std::env::var("OLY_FUZZ_ITERS").map(|v| v.parse().unwrap()).unwrap_or(48);

    let run = |d: &[u8]| {
        let mut spec = vec![0u16; w * h];
        let mut refr = vec![0u16; w * h];
        let a = super::decode(d, &mut spec, w, h, true);
        let b = super::decode(d, &mut refr, w, h, false);
        (a, spec, b, refr)
    };
    let check = |d: &[u8], what: &str| {
        let (a, sa, b, sb) = run(d);
        match (&a, &b) {
            (Ok(()), Ok(())) => assert_eq!(sa, sb, "{what}: sample mismatch"),
            (Err(x), Err(y)) => assert_eq!(x.kind(), y.kind(), "{what}: error kind mismatch"),
            _ => panic!("{what}: one decoder succeeded, the other failed"),
        }
    };

    // Truncation at many points.
    for frac in [0.02, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99] {
        let n = ((body.len() as f64) * frac) as usize;
        check(&body[..n], &format!("truncated {frac}"));
    }
    // Byte mutations, deterministic.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut copy = body.clone();
    for i in 0..iters {
        let at = rng.below(copy.len() as u64) as usize;
        let old = copy[at];
        copy[at] ^= 1 << (rng.below(8) as u32);
        check(&copy, &format!("mutation {i} at {at}"));
        copy[at] = old;
    }
    println!("differential fuzz: {iters} mutations and 7 truncations match");
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn production_cancellation() {
    use flashraw_core::cancel::{self, CancelToken};
    use std::time::Duration;
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let delays = [0u64, 200, 500, 1_000, 2_000, 5_000, 10_000, 20_000];
    for &delay in &delays {
        let token = CancelToken::new();
        let handle_token = token.clone();
        let canceller = std::thread::spawn(move || {
            if delay > 0 {
                std::thread::sleep(Duration::from_micros(delay));
            }
            handle_token.cancel();
        });
        let mut out = vec![0u16; w * h];
        let result = cancel::scope(Some(&token), || super::decode(&body, &mut out, w, h, true));
        canceller.join().unwrap();
        match result {
            Ok(()) => println!("cancel at {delay} us: finished first"),
            Err(e) => {
                assert!(e.is_cancelled(), "cancel at {delay} us returned {e:?}");
                println!("cancel at {delay} us: Cancelled");
            }
        }
    }
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn production_concurrent_decodes() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let mut reference = vec![0u16; w * h];
    super::decode(&body, &mut reference, w, h, false).unwrap();
    for n in [2usize, 4, 8] {
        let t = std::time::Instant::now();
        let results: Vec<Vec<u16>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..n)
                .map(|_| {
                    let body = &body;
                    scope.spawn(move || {
                        let mut out = vec![0u16; w * h];
                        super::decode(body, &mut out, w, h, true).unwrap();
                        out
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let wall = t.elapsed().as_secs_f64() * 1e3;
        for out in &results {
            assert_eq!(out, &reference, "{n} concurrent decodes differ from the reservoir");
        }
        println!(
            "{n} concurrent decodes match; wall {wall:.1} ms, {:.1} ms/image, {:.2} img/s",
            wall / n as f64,
            n as f64 / (wall / 1e3)
        );
    }
    let t = std::time::Instant::now();
    for _ in 0..8 {
        let mut out = vec![0u16; w * h];
        super::decode(&body, &mut out, w, h, true).unwrap();
    }
    let wall = t.elapsed().as_secs_f64() * 1e3;
    println!("8 sequential decodes: wall {wall:.1} ms, {:.1} ms/image, {:.2} img/s", wall / 8.0, 8.0 / (wall / 1e3));
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn speculative_zero_copy() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let block_bytes: usize = std::env::var("OLY_SPEC_BLOCK").map(|v| v.parse().unwrap()).unwrap_or(32768);
    let symbols: usize = std::env::var("OLY_SPEC_SYMBOLS").map(|v| v.parse().unwrap()).unwrap_or(32768);
    let step: usize = std::env::var("OLY_SPEC_STEP").map(|v| v.parse().unwrap()).unwrap_or(96);
    let iters: usize = std::env::var("OLY_SPEC_ITERS").map(|v| v.parse().unwrap()).unwrap_or(5);
    let chunk: usize = std::env::var("OLY_ZC_CHUNK").map(|v| v.parse().unwrap()).unwrap_or(64);
    let workers: usize = std::env::var("OLY_ZC_WORKERS").map(|v| v.parse().unwrap()).unwrap_or(8);
    let prefetch: usize = std::env::var("OLY_ZC_PREFETCH").map(|v| v.parse().unwrap()).unwrap_or(1);
    let pred_threads: usize = std::env::var("OLY_ZC_PRED_THREADS").map(|v| v.parse().unwrap()).unwrap_or(4);
    let predict = std::env::var("OLY_ZC_NOPRED").is_err();
    let first_chunk: usize = std::env::var("OLY_ZC_FIRST_CHUNK").map(|v| v.parse().unwrap()).unwrap_or(16);
    let abort_coverage: f64 = std::env::var("OLY_ZC_ABORT_COVERAGE").map(|v| v.parse().unwrap()).unwrap_or(0.4);
    let min_rows: usize = std::env::var("OLY_ZC_MIN_ROWS").map(|v| v.parse().unwrap()).unwrap_or(96);

    let nblocks = body.len().div_ceil(block_bytes);
    let starts: Vec<(u64, usize)> = (0..nblocks).map(|b| ((b * block_bytes * 8) as u64, symbols)).collect();

    let mut reference = vec![0i32; w * h];
    let t = std::time::Instant::now();
    band_reservoir(&body, &mut reference, w, h);
    let t_reference = t.elapsed().as_secs_f64() * 1e3;
    let reference_out = predict_codes(&reference, w, h);
    let mut production = vec![0u16; w * h];
    super::decode(&body, &mut production, w, h, true).unwrap();
    assert_eq!(production, reference_out, "reference differs from the production decoder");
    let non_edge = (w.saturating_sub(2) * h) as u64;

    let mut times = Vec::new();
    for i in 0..iters.max(1) {
        let (out, st, tm) = run_streaming_zc(
            &body,
            w,
            h,
            &starts,
            block_bytes,
            chunk,
            step,
            workers,
            prefetch,
            pred_threads,
            predict,
            first_chunk,
            abort_coverage,
            min_rows,
        );
        times.push(tm.total);
        if i == 0 {
            if predict {
                assert_eq!(out, reference_out, "zero-copy prediction differs");
            }
            println!(
                "zc: total {:.2} ms; first {:.2}; stitch {:.2}; wait {:.2}; pred cpu {:.2}; copied {} fallback {} matches {} waits {}",
                tm.total,
                tm.first_workers,
                tm.stitch,
                tm.wait,
                tm.pred_cpu,
                st.copied,
                st.fallback,
                st.matches,
                st.waits
            );
            println!(
                "zc: coverage {:.2}%; block {} B; chunk {}; workers {}; prefetch {}; pred threads {}; aborted {} at row {}",
                100.0 * st.copied as f64 / non_edge as f64,
                block_bytes,
                chunk,
                workers,
                prefetch,
                pred_threads,
                st.aborted,
                st.abort_row
            );
        }
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "zc median {:.2} ms; min {:.2} ms; reference {:.2} ms ({} iters)",
        times[times.len() / 2],
        times[0],
        t_reference,
        times.len()
    );

    if std::env::var_os("OLY_ZC_CONCURRENT").is_some() {
        let run = || {
            run_streaming_zc(
                &body,
                w,
                h,
                &starts,
                block_bytes,
                chunk,
                step,
                workers,
                prefetch,
                pred_threads,
                predict,
                first_chunk,
                abort_coverage,
                min_rows,
            )
            .0
        };
        let (a, b) = std::thread::scope(|s| {
            let ha = s.spawn(run);
            let hb = s.spawn(run);
            (ha.join().unwrap(), hb.join().unwrap())
        });
        assert_eq!(a, reference_out, "first concurrent decode differs");
        assert_eq!(b, reference_out, "second concurrent decode differs");
        println!("concurrent: two simultaneous decodes match the reference");
    }
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn speculative_truncated() {
    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let frac: f64 = std::env::var("OLY_ZC_TRUNC").map(|v| v.parse().unwrap()).unwrap_or(0.5);
    let block_bytes: usize = std::env::var("OLY_SPEC_BLOCK").map(|v| v.parse().unwrap()).unwrap_or(32768);
    let symbols: usize = std::env::var("OLY_SPEC_SYMBOLS").map(|v| v.parse().unwrap()).unwrap_or(32768);
    let step: usize = std::env::var("OLY_SPEC_STEP").map(|v| v.parse().unwrap()).unwrap_or(96);
    let chunk: usize = std::env::var("OLY_ZC_CHUNK").map(|v| v.parse().unwrap()).unwrap_or(64);
    let workers: usize = std::env::var("OLY_ZC_WORKERS").map(|v| v.parse().unwrap()).unwrap_or(8);
    let k = ((body.len() as f64) * frac).clamp(1.0, body.len() as f64) as usize;
    let truncated = &body[..k];
    let mut padded = body.clone();
    padded[k..].fill(0);

    let run = |d: &[u8]| {
        let nblocks = d.len().div_ceil(block_bytes);
        let starts: Vec<(u64, usize)> = (0..nblocks).map(|b| ((b * block_bytes * 8) as u64, symbols)).collect();
        let (out, st, _) =
            run_streaming_zc(d, w, h, &starts, block_bytes, chunk, step, workers, 1, 4, true, 32, 0.0, 96);
        (out, st)
    };
    let (a, sa) = run(truncated);
    let (b, sb) = run(&padded);
    assert_eq!(a, b, "truncated and zero-padded streams decode differently");
    println!(
        "truncated at {} of {} bytes: both decodes match (copied {} vs {}, fallback {} vs {})",
        k,
        body.len(),
        sa.copied,
        sb.copied,
        sa.fallback,
        sb.fallback
    );
}

#[cfg(feature = "rayon")]
#[test]
#[ignore = "experiment; needs OLY_BENCH_BODY/OLY_BENCH_W/OLY_BENCH_H"]
fn speculative_checkpoints() {
    use rayon::prelude::*;

    let body = std::fs::read(std::env::var("OLY_BENCH_BODY").expect("OLY_BENCH_BODY")).unwrap();
    let w: usize = std::env::var("OLY_BENCH_W").unwrap().parse().unwrap();
    let h: usize = std::env::var("OLY_BENCH_H").unwrap().parse().unwrap();
    let block_bytes: usize = std::env::var("OLY_SPEC_BLOCK").map(|v| v.parse().unwrap()).unwrap_or(4096);
    let symbols: usize = std::env::var("OLY_SPEC_SYMBOLS").map(|v| v.parse().unwrap()).unwrap_or(4096);
    let step: usize = std::env::var("OLY_SPEC_STEP").map(|v| v.parse().unwrap()).unwrap_or(16);
    let iters: usize = std::env::var("OLY_SPEC_ITERS").map(|v| v.parse().unwrap()).unwrap_or(5);
    let nblocks = body.len().div_ceil(block_bytes);
    let extra_interval: usize = std::env::var("OLY_SPEC_EXTRA").map(|v| v.parse().unwrap()).unwrap_or(0);
    let extra_symbols: usize = std::env::var("OLY_SPEC_EXTRA_SYMBOLS").map(|v| v.parse().unwrap()).unwrap_or(2048);

    let mut reference = vec![0i32; w * h];
    let t = std::time::Instant::now();
    band_reservoir(&body, &mut reference, w, h);
    let t_reference = t.elapsed().as_secs_f64() * 1e3;

    let mut starts: Vec<(u64, usize)> = (0..nblocks).map(|b| ((b * block_bytes * 8) as u64, symbols)).collect();
    let extra_count = body.len().checked_div(extra_interval).unwrap_or(0);
    for e in 1..extra_count {
        let byte = e * extra_interval;
        if byte % block_bytes != 0 {
            starts.push(((byte * 8) as u64, extra_symbols));
        }
    }
    let t = std::time::Instant::now();
    let blocks: Vec<BlockResult> = starts.par_iter().map(|&(start, n)| block_worker(&body, start, n, step)).collect();
    let t_workers = t.elapsed().as_secs_f64() * 1e3;

    let t = std::time::Instant::now();
    let mut gcps: Vec<Gcp> = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        for (ci, cp) in b.checkpoints.iter().enumerate() {
            gcps.push(Gcp { pos: cp.pos, block: bi as u32, cp: ci as u32 });
        }
    }
    gcps.par_sort_unstable_by_key(|g| g.pos);
    let t_index = t.elapsed().as_secs_f64() * 1e3;

    let mut t_stitch_v = Vec::with_capacity(iters);
    let mut t_copy_v = Vec::with_capacity(iters);
    let mut t_pred_v = Vec::with_capacity(iters);
    let mut stats = StitchStats::default();
    let mut first = true;
    for _ in 0..iters.max(1) {
        let mut all_segments = Vec::new();
        let t = std::time::Instant::now();
        let (mut codes, st) = stitch_core(&body, w, h, &blocks, &gcps, u64::MAX, |_out, segs, _r0, _rows| {
            all_segments.extend_from_slice(segs);
        });
        t_stitch_v.push(t.elapsed().as_secs_f64() * 1e3);
        if first {
            stats = st;
        }

        let t = std::time::Instant::now();
        copy_segments(&mut codes, &blocks, &all_segments);
        t_copy_v.push(t.elapsed().as_secs_f64() * 1e3);
        if first {
            assert_eq!(codes, reference, "stitched codes differ from the sequential decoder");
            first = false;
        }

        let t = std::time::Instant::now();
        let _ = predict_codes(&codes, w, h);
        t_pred_v.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    };
    let t_stitch = median(&mut t_stitch_v);
    let t_copy = median(&mut t_copy_v);
    let t_prediction = median(&mut t_pred_v);
    let reference_out = predict_codes(&reference, w, h);
    let out = predict_codes(&reference, w, h);
    assert_eq!(out, reference_out, "prediction differs");

    let mut t_pipe_v = Vec::new();
    let mut pipe_stats = StitchStats::default();
    for i in 0..iters.max(1) {
        let t = std::time::Instant::now();
        let (pcodes, st, pout) = run_pipeline(&body, w, h, &blocks, &gcps);
        t_pipe_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            pipe_stats = st;
            assert_eq!(pcodes, reference, "pipelined codes differ");
            assert_eq!(pout, reference_out, "pipelined prediction differs");
        }
    }
    let t_pipe = median(&mut t_pipe_v);

    let mut t_pipe4_v = Vec::new();
    let mut pipe4_stats = StitchStats::default();
    for i in 0..iters.max(1) {
        let t = std::time::Instant::now();
        let (pcodes, st, pout) = run_pipeline_four(&body, w, h, &blocks, &gcps);
        t_pipe4_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            pipe4_stats = st;
            assert_eq!(pcodes, reference, "four-thread pipeline codes differ");
            assert_eq!(pout, reference_out, "four-thread pipeline prediction differs");
        }
    }
    let t_pipe4 = median(&mut t_pipe4_v);

    let mut t_par_serial_v = Vec::new();
    let mut t_par_v = Vec::new();
    for i in 0..iters.max(1) {
        let t = std::time::Instant::now();
        let par_out = predict_codes_parity(&reference, w, h);
        t_par_serial_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            assert_eq!(par_out, reference_out, "parity prediction differs");
        }

        let t = std::time::Instant::now();
        let par2_out = predict_codes_parity_parallel(&reference, w, h);
        t_par_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            assert_eq!(par2_out, reference_out, "parallel parity prediction differs");
        }
    }
    let t_par_serial = median(&mut t_par_serial_v);
    let t_par = median(&mut t_par_v);

    let mut t_four_serial_v = Vec::new();
    let mut t_four_v = Vec::new();
    for i in 0..iters.max(1) {
        let t = std::time::Instant::now();
        let four_out = predict_codes_four_serial(&reference, w, h);
        t_four_serial_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            assert_eq!(four_out, reference_out, "four-chain serial prediction differs");
        }

        let t = std::time::Instant::now();
        let four_par_out = predict_codes_four(&reference, w, h);
        t_four_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            assert_eq!(four_par_out, reference_out, "four-chain prediction differs");
        }
    }
    let t_four_serial = median(&mut t_four_serial_v);
    let t_four = median(&mut t_four_v);

    let probe_blocks = (nblocks / 20).max(1).min(nblocks);
    let mut probe_gcps: Vec<Gcp> = Vec::new();
    for (bi, b) in blocks.iter().take(probe_blocks).enumerate() {
        for (ci, cp) in b.checkpoints.iter().enumerate() {
            probe_gcps.push(Gcp { pos: cp.pos, block: bi as u32, cp: ci as u32 });
        }
    }
    probe_gcps.sort_unstable_by_key(|g| g.pos);
    let probe_bits = (probe_blocks * block_bytes * 8) as u64;
    let t = std::time::Instant::now();
    let (_, probe_stats) = stitch_core(&body, w, h, &blocks[..probe_blocks], &probe_gcps, probe_bits, |_, _, _, _| {});
    let t_probe = t.elapsed().as_secs_f64() * 1e3;
    let probe_rows = probe_stats.row_sync.len();
    let probe_non_edge = w.saturating_sub(2).saturating_mul(probe_rows) as u64;
    let probe_cov = if probe_non_edge == 0 { 0.0 } else { 100.0 * probe_stats.copied as f64 / probe_non_edge as f64 };
    let probe_cost = t_probe + t_workers * probe_blocks as f64 / nblocks as f64;

    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    let mut t_neon_v = Vec::new();
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    for i in 0..iters.max(1) {
        let t = std::time::Instant::now();
        let out_neon = predict_codes_neon(&reference, w, h);
        t_neon_v.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 && out_neon != reference_out {
            for idx in 0..out_neon.len() {
                if out_neon[idx] != reference_out[idx] {
                    let y = idx / w;
                    let x = idx % w;
                    println!(
                        "NEON first mismatch at x={} y={}: neon {} scalar {}",
                        x, y, out_neon[idx], reference_out[idx]
                    );
                    for yy in y.saturating_sub(2)..=(y + 2).min(h - 1) {
                        for xx in x.saturating_sub(2)..=(x + 2).min(w - 1) {
                            let i = yy * w + xx;
                            print!(
                                "({xx},{yy}) neon {} scalar {} code {}",
                                out_neon[i], reference_out[i], reference[i]
                            );
                            println!();
                        }
                    }
                    panic!("NEON prediction differs");
                }
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    let t_neon = median(&mut t_neon_v);

    let spec_symbols: usize = blocks.iter().map(|b| b.residuals.len()).sum();
    let spec_bytes: usize = blocks.iter().map(|b| b.residuals.len() * 4).sum();
    let cp_count: usize = blocks.iter().map(|b| b.checkpoints.len()).sum();
    let cp_bytes = cp_count * std::mem::size_of::<Checkpoint>();
    let non_edge = (w.saturating_sub(2) * h) as u64;
    println!("block {} B, {} symbols/worker, step {}; blocks {}", block_bytes, symbols, step, nblocks);
    println!(
        "reference {:.2} ms; workers {:.2} ms; index {:.2} ms; stitch {:.2} ms; copy {:.2} ms; entropy total {:.2} ms; prediction {:.2} ms; full {:.2} ms",
        t_reference,
        t_workers,
        t_index,
        t_stitch,
        t_copy,
        t_workers + t_index + t_stitch + t_copy,
        t_prediction,
        t_workers + t_index + t_stitch + t_copy + t_prediction
    );
    println!(
        "copied {} of {} non-edge symbols ({:.2}%), fallback {} symbols, matches {}, checkpoints checked {}",
        stats.copied,
        non_edge,
        100.0 * stats.copied as f64 / non_edge as f64,
        stats.fallback,
        stats.matches,
        stats.checked
    );
    let matched_rows: Vec<u32> = stats.row_sync.iter().copied().filter(|&v| v != u32::MAX).collect();
    let no_match = stats.row_sync.len() - matched_rows.len();
    let mut sync_sorted = matched_rows.clone();
    sync_sorted.sort_unstable();
    let pick = |q: f64| {
        if sync_sorted.is_empty() { 0 } else { sync_sorted[((sync_sorted.len() - 1) as f64 * q) as usize] }
    };
    let mean = if sync_sorted.is_empty() {
        0.0
    } else {
        sync_sorted.iter().map(|&v| v as f64).sum::<f64>() / sync_sorted.len() as f64
    };
    println!(
        "row re-sync: {} matched, {} no-match, fallback-before-first-copy mean {:.1} median {} p95 {}",
        matched_rows.len(),
        no_match,
        mean,
        pick(0.5),
        pick(0.95)
    );
    println!(
        "probe: {} blocks, {} rows, coverage {:.2}%, cost {:.2} ms; decision {}",
        probe_blocks,
        probe_rows,
        probe_cov,
        probe_cost,
        if probe_cov < 40.0 { "sequential" } else { "speculative" }
    );
    println!(
        "pipeline: stitch+predict wall {:.2} ms; entropy (workers+index+wall) {:.2} ms; full {:.2} ms; copied {}",
        t_pipe,
        t_workers + t_index + t_pipe,
        t_workers + t_index + t_pipe,
        pipe_stats.copied
    );
    println!(
        "four-thread pipeline: wall {:.2} ms; full (workers+index+wall) {:.2} ms; copied {}",
        t_pipe4,
        t_workers + t_index + t_pipe4,
        pipe4_stats.copied
    );

    let chunk_blocks: usize = std::env::var("OLY_SPEC_CHUNK").map(|v| v.parse().unwrap()).unwrap_or(32);
    let worker_threads: usize = std::env::var("OLY_SPEC_WORKERS").map(|v| v.parse().unwrap()).unwrap_or(6);
    let mut t_stream_v = Vec::new();
    for i in 0..iters.max(1) {
        let (scodes, sout, stimes) = run_streaming(&body, w, h, &starts, chunk_blocks, step, worker_threads);
        t_stream_v.push(stimes.total);
        if i == 0 {
            assert_eq!(scodes, reference, "streaming codes differ");
            assert_eq!(sout, reference_out, "streaming prediction differs");
            println!(
                "streaming: total {:.2} ms; first workers {:.2} ms; stitch {:.2} ms; copy {:.2} ms; wait {:.2} ms; chunks {}; copied {} fallback {} matches {}",
                stimes.total,
                stimes.first_workers,
                stimes.stitch,
                stimes.copy,
                stimes.wait,
                nblocks.div_ceil(chunk_blocks.max(1)),
                stimes.copied,
                stimes.fallback,
                stimes.matches
            );
            println!("streaming worker threads {}", worker_threads);
        }
    }
    let t_stream = median(&mut t_stream_v);
    println!("streaming median {:.2} ms", t_stream);

    let zc_chunk: usize = std::env::var("OLY_ZC_CHUNK").map(|v| v.parse().unwrap()).unwrap_or(chunk_blocks);
    let zc_workers: usize = std::env::var("OLY_ZC_WORKERS").map(|v| v.parse().unwrap()).unwrap_or(worker_threads);
    let zc_prefetch: usize = std::env::var("OLY_ZC_PREFETCH").map(|v| v.parse().unwrap()).unwrap_or(1);
    let zc_predict = std::env::var("OLY_ZC_NOPRED").is_err();
    let zc_pred_threads: usize = std::env::var("OLY_ZC_PRED_THREADS").map(|v| v.parse().unwrap()).unwrap_or(4);
    let mut t_zc_v = Vec::new();
    for i in 0..iters.max(1) {
        let (zout, zstats, ztimes) = run_streaming_zc(
            &body,
            w,
            h,
            &starts,
            block_bytes,
            zc_chunk,
            step,
            zc_workers,
            zc_prefetch,
            zc_pred_threads,
            zc_predict,
            0,
            0.0,
            128,
        );
        t_zc_v.push(ztimes.total);
        if i == 0 {
            if zc_predict {
                assert_eq!(zout, reference_out, "zero-copy prediction differs");
            }
            println!(
                "zero-copy: total {:.2} ms; first workers {:.2} ms; stitch {:.2} ms; wait {:.2} ms; pred cpu {:.2} ms; chunks {}; copied {} fallback {} matches {} checked {} waits {}",
                ztimes.total,
                ztimes.first_workers,
                ztimes.stitch,
                ztimes.wait,
                ztimes.pred_cpu,
                nblocks.div_ceil(zc_chunk.max(1)),
                zstats.copied,
                zstats.fallback,
                zstats.matches,
                zstats.checked,
                zstats.waits
            );
            println!("zero-copy config: chunk {} workers {} prefetch {}", zc_chunk, zc_workers, zc_prefetch);
        }
    }
    let t_zc = median(&mut t_zc_v);
    println!("zero-copy median {:.2} ms", t_zc);
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    println!("NEON prediction {:.2} ms (scalar {:.2} ms)", t_neon, t_prediction);
    println!(
        "parity prediction: serial {:.2} ms, two threads {:.2} ms (scalar {:.2} ms)",
        t_par_serial, t_par, t_prediction
    );
    println!("four-chain prediction: serial {:.2} ms, four threads {:.2} ms", t_four_serial, t_four);
    println!(
        "speculative {} symbols ({:.1}% of true), discarded {:.1}%, memory {:.1} MB residuals + {:.1} MB checkpoints",
        spec_symbols,
        100.0 * spec_symbols as f64 / (w * h) as f64,
        100.0 * (spec_symbols as f64 - stats.copied as f64) / spec_symbols as f64,
        spec_bytes as f64 / (1024.0 * 1024.0),
        cp_bytes as f64 / (1024.0 * 1024.0)
    );
}
