//! Speculative Olympus entropy decoder used by the default-parameter fast path.
//!
//! The stream is a self-synchronizing adaptive code: a decoder started at an arbitrary bit
//! position converges on the true symbol boundaries after a few dozen symbols. Block workers
//! therefore decode a fixed number of symbols from regularly spaced bit positions in parallel,
//! store the residuals and a checkpoint every [`STEP`] symbols, and a sequential stitcher jumps
//! between matching checkpoints. It decodes the gaps (the two EDGE symbols of every row and the
//! short post-EDGE resynchronization) with the ordinary reservoir.
//!
//! Residuals are never copied: a completed band is a list of spans that name either a fragment
//! of a block's residual buffer or a run in the band's own fallback buffer. Prediction reads
//! them directly and carries `west`, `north-west` and the smoothing term across spans. Blocks
//! are reference counted by the bands that use them.
//!
//! Everything runs inside the caller's Rayon pool: one task per speculative block is spawned onto
//! the current scope, and a semaphore caps how many block tasks run at once. Four dedicated
//! prediction threads are created for the duration of the decode and counted in the thread
//! budget: with `n` workers the block cap is `n - 5`, leaving room for the four chains and the
//! stitcher. A decode never creates an unbounded number of threads, and `DecodeOptions::threads`
//! keeps its usual meaning. Cancellation is carried into every spawned task and checked in the
//! block workers, the stitcher and the prediction workers.
//!
//! If the stream does not self-synchronize (some E-M1 II / E-M5 III / high-resolution scenes),
//! coverage stays low: after [`MIN_ROWS`] the stitcher aborts, waits for the bands already emitted,
//! and the production reservoir continues from the exact row, bit position and channel state. The
//! rows already predicted are reused.
//!
//! `fast::decode` only attempts this path when parallelism is allowed, the image is at least
//! [`MIN_SAMPLES`], the stream is at least 1 MiB and at least [`MIN_THREADS`] workers are
//! available. Any non-cancellation error falls back to the reservoir from row 0, which produces
//! the reference result or error for every input.

use super::*;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Yield to the pool while waiting, so the calling thread (the stitcher) can run prediction or
/// chunk tasks instead of idling. Outside a Rayon worker it falls back to an OS yield.
#[inline]
fn wait_tick() {
    if rayon::current_thread_index().is_some() {
        rayon::yield_now();
    } else {
        std::thread::yield_now();
    }
}

/// Byte spacing of speculative starts.
const BLOCK_BYTES: usize = 32768;
/// Symbols each block worker decodes; more than a block spans, so consecutive blocks overlap.
const SYMBOLS: usize = 32768;
/// Checkpoints per block, in symbols.
const STEP: usize = 96;
/// Blocks in a chunk after the first.
const CHUNK_BLOCKS: usize = 64;
/// Blocks in the first chunk: enough to reach the probe row with little wasted work.
const FIRST_CHUNK: usize = 32;
/// Rows before the first coverage decision.
const MIN_ROWS: usize = 96;
/// Below this non-edge coverage the stitcher hands the rest to the reservoir.
const ABORT_COVERAGE: f64 = 0.4;
/// Smallest images worth speculating on.
const MIN_SAMPLES: usize = 4_000_000;
/// Fewer pool threads leave too little room for four prediction workers and chunk work.
const MIN_THREADS: usize = 8;
/// Speculative blocks hold about four times the compressed body; skip absurd inputs rather than
/// allocate unbounded memory for them.
const MAX_BODY: usize = 128 << 20;

/// Parity-free entropy state at a checkpoint: `next` is the channel of the next symbol, `other`
/// the other one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Canon {
    next: (u32, i32),
    other: (u32, i32),
}

fn canon_spec(wbits: [u32; 2], run: [i32; 2], parity: usize) -> Canon {
    let other = 1 - parity;
    Canon { next: (wbits[parity], run[parity].min(3)), other: (wbits[other], run[other].min(3)) }
}

/// A checkpoint at a speculative symbol boundary.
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
        if i & 0xFFF == 0 && flashraw_core::cancel::is_cancelled() {
            break;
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
pub(super) struct BandTask {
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

struct Stats {
    copied: u64,
    fallback: u64,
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

/// One (row parity, column parity) chain over a completed band.
fn predict_band_zc(task: &BandTask, base: usize, w: usize, rp: usize, cp: usize) {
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
            // Columns of this worker's parity only; the other parity belongs to another task.
            let start = lo + ((cp + 2 - lo % 2) % 2);
            match s.kind {
                SpanKind::Block { block, src } => {
                    let res = task.blocks[block as usize].residuals.as_ptr();
                    let src = src as usize;
                    let mut c = start;
                    while c < hi {
                        let n = i32::from(unsafe { *np.add(c) });
                        let v = chain.step(unsafe { *res.add(src + (c - lo)) }, n);
                        // SAFETY: rows and columns are disjoint between the four tasks.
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
}

struct Stitcher<'a> {
    d: &'a [u8],
    bits: Bits,
    c0: Chan,
    c1: Chan,
    row: usize,
    limit: u64,
    /// Bit position at the end of the newest received chunk.
    horizon: u64,
    /// Min-heap over each live block's next unconsumed checkpoint.
    heap: BinaryHeap<Reverse<(u64, u32)>>,
    /// Cached heap top, so the per-symbol loop compares against one scalar.
    frontier: u64,
    store: Vec<Option<BlockEntry>>,
    stats: Stats,
    band_start: usize,
    band_spans: Vec<Span>,
    band_fallback: Vec<i32>,
    band_blocks: Vec<Arc<BlockResult>>,
    fb_run: Option<(usize, u32)>,
    fb_len: usize,
    aborted: bool,
    cancelled: bool,
    exhausted_row: Option<usize>,
}

impl<'a> Stitcher<'a> {
    fn new(d: &'a [u8], w: usize) -> Self {
        Stitcher {
            d,
            bits: Bits::new(d, 0),
            c0: Chan::default(),
            c1: Chan::default(),
            row: 0,
            limit: bit_limit(d),
            horizon: 0,
            heap: BinaryHeap::new(),
            frontier: u64::MAX,
            store: Vec::new(),
            stats: Stats { copied: 0, fallback: 0, aborted: false, abort_row: 0 },
            band_start: 0,
            band_spans: Vec::new(),
            band_fallback: Vec::with_capacity(BAND_ROWS * w),
            band_blocks: Vec::new(),
            fb_run: None,
            fb_len: 0,
            aborted: false,
            cancelled: false,
            exhausted_row: None,
        }
    }

    /// Register a finished chunk. Its checkpoint frontier joins the online merge; its residuals
    /// are kept alive until every band that references them has been predicted.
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

    /// Append a fallback residual. The buffer holds a whole band, so the hot loop never
    /// reallocates or checks capacity.
    #[inline(always)]
    fn push_fb(&mut self, raw: i32) {
        debug_assert!(self.fb_len < self.band_fallback.capacity());
        // SAFETY: the capacity is `BAND_ROWS * w`, and a band never holds more symbols.
        unsafe { *self.band_fallback.as_mut_ptr().add(self.fb_len) = raw };
        self.fb_len += 1;
    }

    fn emit_band<F: FnMut(Arc<BandTask>)>(&mut self, w: usize, r0: usize, rows: usize, emit: &mut F) {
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
        emit(task);
        self.band_start = r0 + rows;
    }

    /// Decode/stitch as far as the received chunks allow. Returns when `row == h`, when the
    /// horizon is reached and `more` chunks are still to come, or when a coverage check aborts.
    fn stitch<F: FnMut(Arc<BandTask>)>(&mut self, w: usize, h: usize, more: bool, emit: &mut F) {
        while self.row < h {
            if flashraw_core::cancel::is_cancelled() {
                self.cancelled = true;
                break;
            }
            let row = self.row;
            let row_start = self.bits.pos();
            if more && row_start >= self.horizon {
                self.discard_before(row_start);
                if self.frontier == u64::MAX {
                    break;
                }
            }
            let row_safe = row_start + 31 * w as u64 + 128 <= 8 * self.d.len() as u64;
            let band_row = row - self.band_start;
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
                col += 1;
            }
            self.flush_fallback();
            self.row = row + 1;
            // The reservoir gives up when a finished row consumes bits past the payload.
            if self.bits.pos() > self.limit {
                self.exhausted_row = Some(row);
                break;
            }
            if (row + 1) % BAND_ROWS == 0 || row + 1 == h {
                let rows = row + 1 - self.band_start;
                self.emit_band(w, self.band_start, rows, emit);
            }
            if self.row < h
                && self.row >= MIN_ROWS
                && self.row % BAND_ROWS == 0
                && self.band_start == self.row
                && !self.stats.aborted
            {
                let denom = (self.stats.copied + self.stats.fallback).saturating_sub(2 * self.row as u64);
                if denom > 0 && (self.stats.copied as f64) < ABORT_COVERAGE * denom as f64 {
                    self.stats.aborted = true;
                    self.stats.abort_row = self.row;
                    self.aborted = true;
                    break;
                }
            }
            if flashraw_core::cancel::is_cancelled() {
                self.cancelled = true;
                break;
            }
        }
    }

    fn finish<F: FnMut(Arc<BandTask>)>(&mut self, w: usize, h: usize, emit: &mut F) {
        if self.row < h && !self.cancelled && !self.aborted {
            self.stitch(w, h, false, emit);
        }
        if self.band_start < h && self.exhausted_row.is_none() && !self.cancelled && !self.aborted {
            let rows = h - self.band_start;
            self.emit_band(w, self.band_start, rows, emit);
        }
    }
}

/// Caps the number of block tasks running at once, leaving room for the four dedicated
/// prediction threads and the stitcher. Blocked tasks wait on a condition variable, so they do
/// not consume CPU; the prediction threads never wait on this lid.
struct Semaphore {
    permits: std::sync::Mutex<usize>,
    cv: std::sync::Condvar,
}

impl Semaphore {
    fn new(n: usize) -> Arc<Self> {
        Arc::new(Semaphore { permits: std::sync::Mutex::new(n.max(1)), cv: std::sync::Condvar::new() })
    }

    fn acquire(self: &Arc<Self>) -> Permit {
        let mut n = self.permits.lock().unwrap();
        while *n == 0 {
            n = self.cv.wait(n).unwrap();
        }
        *n -= 1;
        Permit(Arc::clone(self))
    }
}

struct Permit(Arc<Semaphore>);

impl Drop for Permit {
    fn drop(&mut self) {
        *self.0.permits.lock().unwrap() += 1;
        self.0.cv.notify_one();
    }
}

/// Spawn one task per speculative block of a chunk. Flat tasks let Rayon distribute them across
/// every free worker; a single task running `par_iter` over the block list competes poorly with the
/// four prediction chains that share the same pool.
fn spawn_chunk<'scope>(
    scope: &rayon::Scope<'scope>,
    d: &'scope [u8],
    starts: &'scope [(u64, usize)],
    base_id: usize,
    sem: &Arc<Semaphore>,
) -> (std::sync::mpsc::Receiver<Arc<BlockResult>>, usize, u64) {
    let (tx, rx) = std::sync::mpsc::channel::<Arc<BlockResult>>();
    for &(start, n) in starts {
        let tx = tx.clone();
        let token = flashraw_core::cancel::current();
        let sem = Arc::clone(sem);
        scope.spawn(move |_| {
            let _guard = flashraw_core::cancel::enter(token);
            let _permit = sem.acquire();
            let _ = tx.send(Arc::new(block_worker(d, start, n, STEP)));
        });
    }
    let end_byte = ((base_id + starts.len()) * BLOCK_BYTES).min(d.len());
    (rx, starts.len(), end_byte as u64 * 8)
}

/// Decode a default-parameter stream with the speculative pipeline. The output buffer is fully
/// written on `Ok`; on `Err` the caller discards it.
pub(super) fn decode(d: &[u8], out: &mut [u16], w: usize, h: usize) -> Result<()> {
    let nblocks = d.len().div_ceil(BLOCK_BYTES);
    let starts: Vec<(u64, usize)> = (0..nblocks).map(|b| ((b * BLOCK_BYTES * 8) as u64, SYMBOLS)).collect();
    let first = FIRST_CHUNK.min(starts.len());
    let mut chunks: Vec<(usize, &[(u64, usize)])> = Vec::new();
    let mut at = 0;
    while at < starts.len() {
        let size = if chunks.is_empty() { first } else { CHUNK_BLOCKS }.min(starts.len() - at);
        chunks.push((at, &starts[at..at + size]));
        at += size;
    }

    let base = out.as_mut_ptr() as usize;
    let token = flashraw_core::cancel::current();

    // Leave room for the four prediction threads and the stitcher.
    let block_permits = flashraw_core::par::threads().saturating_sub(5).max(1);
    let sem = Semaphore::new(block_permits);
    let (cancelled, resume, exhausted_row) = std::thread::scope(|tscope| {
        // Four dedicated prediction threads. They are counted in the thread budget: block tasks
        // are capped at `threads - 5`, leaving room for these four and the stitcher.
        let mut senders = Vec::with_capacity(4);
        for rp in 0..2 {
            for cp in 0..2 {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<BandTask>>(8);
                senders.push(tx);
                let token = token.clone();
                tscope.spawn(move || {
                    let _guard = flashraw_core::cancel::enter(token);
                    while let Ok(task) = rx.recv() {
                        if !flashraw_core::cancel::is_cancelled() {
                            predict_band_zc(&task, base, w, rp, cp);
                        }
                    }
                });
            }
        }

        let result = rayon::scope(|scope| {
            let mut emit = |task: Arc<BandTask>| {
                if flashraw_core::cancel::is_cancelled() {
                    return;
                }
                for tx in &senders {
                    let _ = tx.send(Arc::clone(&task));
                }
            };

            let mut queue: VecDeque<(std::sync::mpsc::Receiver<Arc<BlockResult>>, usize, u64)> = VecDeque::new();
            let mut next = 0usize;
            let spawn_one = |ci: usize| {
                let (base_id, chunk) = chunks[ci];
                spawn_chunk(scope, d, chunk, base_id, &sem)
            };
            while next < chunks.len() && queue.is_empty() {
                queue.push_back(spawn_one(next));
                next += 1;
            }

            let mut stitcher = Stitcher::new(d, w);
            for ci in 0..chunks.len() {
                let (rx, count, end_bit) = queue.pop_front().unwrap();
                let mut blocks = Vec::with_capacity(count);
                while blocks.len() < count {
                    match rx.try_recv() {
                        Ok(block) => blocks.push(block),
                        Err(std::sync::mpsc::TryRecvError::Empty) => wait_tick(),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            panic!("Olympus block worker exited before finishing a chunk")
                        }
                    }
                }
                stitcher.add_chunk(blocks, end_bit);
                if next < chunks.len() && !stitcher.cancelled {
                    queue.push_back(spawn_one(next));
                    next += 1;
                }
                let more = ci + 1 < chunks.len();
                stitcher.stitch(w, h, more, &mut emit);
                if stitcher.aborted || stitcher.cancelled || stitcher.exhausted_row.is_some() {
                    break;
                }
            }
            if stitcher.exhausted_row.is_none() && !stitcher.cancelled {
                stitcher.finish(w, h, &mut emit);
            }
            let cancelled = stitcher.cancelled || flashraw_core::cancel::is_cancelled();
            let resume = if stitcher.aborted && !cancelled {
                Some((stitcher.row, stitcher.bits.pos(), stitcher.c0, stitcher.c1))
            } else {
                None
            };
            (cancelled, resume, stitcher.exhausted_row)
        });
        drop(senders);
        result
    });

    if cancelled || flashraw_core::cancel::is_cancelled() {
        return Err(Error::Cancelled);
    }
    if let Some(row) = exhausted_row {
        return Err(exhausted(row, h));
    }
    if let Some((row, pos, c0, c1)) = resume {
        let mut ent = Entropy { body: d, pos, limit: bit_limit(d), ch: [c0, c1] };
        pipelined_from(&mut ent, out, w, h, row)?;
    }
    Ok(())
}

/// Bounds how many decodes speculate at once, so simultaneous images cannot multiply the four
/// prediction threads without limit. Extra decodes take the reservoir path.
static ACTIVE_SPEC: AtomicUsize = AtomicUsize::new(0);

fn max_spec_decodes() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).max(1))
}

pub(super) struct SpecPermit;

impl SpecPermit {
    pub(super) fn acquire() -> Option<SpecPermit> {
        let max = max_spec_decodes();
        let mut n = ACTIVE_SPEC.load(Ordering::Relaxed);
        loop {
            if n >= max {
                return None;
            }
            match ACTIVE_SPEC.compare_exchange_weak(n, n + 1, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return Some(SpecPermit),
                Err(current) => n = current,
            }
        }
    }
}

impl Drop for SpecPermit {
    fn drop(&mut self) {
        ACTIVE_SPEC.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether the speculative path is worth trying for this stream.
pub(super) fn suitable(w: usize, h: usize, body_len: usize) -> bool {
    w.checked_mul(h).is_some_and(|n| n >= MIN_SAMPLES)
        && h > 2 * BAND_ROWS
        && ((1 << 20)..=MAX_BODY).contains(&body_len)
        && flashraw_core::par::threads() >= MIN_THREADS
}
