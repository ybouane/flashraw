//! Parsing several parts of the stream at once.
//!
//! The code is adaptive, so nothing says where a symbol starts in the middle of the stream. A
//! parser started at an arbitrary bit nevertheless falls into step with the true symbol
//! boundaries after some tens of symbols, and its adaptation state converges with them. So the
//! stream is cut into blocks that are parsed independently, each recording its position and state
//! every [`STEP`] symbols. A stitcher then walks the true stream: where its position and state
//! equal a recorded checkpoint, the block's residuals from there on are the true ones and are
//! taken as they are; elsewhere (the first two columns of every row, which a block cannot know,
//! and the stretch until a block is in step again) it parses itself.
//!
//! Three stages run side by side on the Rayon pool, joined once per group of blocks: parse group
//! `n + 1`, stitch group `n`, reconstruct the rows stitched from group `n - 1` (as four
//! independent chains, one for each pairing of a row parity with a column parity). The stages
//! take no lock, wait for nothing but each other's join and create no thread, and the memory in
//! use is that of two groups whatever the size of the file.
//!
//! Some streams fall into step too rarely for this to pay. The stitcher measures the share it
//! could take from the blocks and, when it is too small, hands over to the pipelined decoder at
//! the row it reached.

use super::*;
use flashraw_core::cancel::{self, CancelToken};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// Symbols between checkpoints. Even, so a jump keeps the column parity.
const STEP: usize = 96;
/// Share of the samples (the first two columns aside) that must come from blocks to go on.
const MIN_COVERAGE: f64 = 0.4;
/// Smallest images and streams worth splitting.
const MIN_SAMPLES: usize = 4_000_000;
const MIN_BYTES: usize = 1 << 20;
/// Smallest pool worth splitting on. Parsing the blocks costs about as much again as parsing the
/// stream once, and the other stages need workers of their own: below this the gain is small.
const MIN_THREADS: usize = 4;
/// Blocks of the first group, which also serves to try the stream: the loss is small when it
/// turns out not to fall into step.
const PROBE_BLOCKS: usize = 8;
/// [`Segment::block`] of residuals the stitcher parsed itself.
const OWN: u32 = u32::MAX;

/// The right to split one decode, given back when dropped.
///
/// Splitting spends about twice the processor time of the pipeline to finish sooner. That is
/// worth it for a decode that has the machine to itself, not for a batch decoding many files at
/// once, so a single decode splits at a time and the others take the pipeline.
pub(super) struct Turn(());

static SPLITTING: AtomicBool = AtomicBool::new(false);

impl Drop for Turn {
    fn drop(&mut self) {
        SPLITTING.store(false, Ordering::Release);
    }
}

/// How to split a stream of `bytes` for `w` x `h` samples, when that pays and no other decode
/// is splitting.
pub(super) fn claim(w: usize, h: usize, bytes: usize) -> Option<(Layout, Turn)> {
    let large = w.saturating_mul(h) >= MIN_SAMPLES && bytes >= MIN_BYTES;
    if !large || flashraw_core::par::threads() < MIN_THREADS {
        return None;
    }
    SPLITTING.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).ok()?;
    Some((Layout::for_pool(), Turn(())))
}

/// How the stream is cut. Tests use small blocks to cover many boundaries with small images.
#[derive(Clone, Copy)]
pub(super) struct Layout {
    /// Bytes between the starts of consecutive blocks.
    block: usize,
    /// Bytes a block reads past the start of the next, which needs that long to fall into step.
    overlap: usize,
    /// Blocks parsed per step.
    group: usize,
}

impl Layout {
    fn for_pool() -> Layout {
        let group = flashraw_core::par::threads().clamp(8, 48);
        Layout { block: 32 << 10, overlap: 4 << 10, group }
    }
}

pub(super) enum Outcome<'a> {
    /// All rows are decoded; `copied` samples were taken from the blocks.
    Complete {
        #[cfg_attr(not(test), allow(dead_code))]
        copied: usize,
    },
    /// Rows before `row` are decoded; `entropy` continues from there.
    Resume { row: usize, entropy: Entropy<'a> },
}

/// Adaptation state at a symbol boundary, without saying which column parity each channel serves
/// (a block does not know it): that of the next symbol's channel and that of the other.
#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    next: (u8, u8),
    other: (u8, u8),
}

fn state(next: &Chan, other: &Chan) -> State {
    // Both fields fit: the width is at most 15, and runs beyond the switch behave alike.
    let key = |c: &Chan| (c.wbits as u8, c.run.min(RUN_SWITCH) as u8);
    State { next: key(next), other: key(other) }
}

fn channel((wbits, run): (u8, u8)) -> Chan {
    Chan { wbits: u32::from(wbits), run: i32::from(run) }
}

struct Checkpoint {
    pos: u64,
    state: State,
    /// Residuals the block had parsed before this point.
    index: usize,
}

/// One parsed part of the stream. Its buffers are used again for a later block, so that a decode
/// does not allocate for each of its thousands of blocks.
#[derive(Default)]
struct Block {
    start: u64,
    residuals: Vec<i32>,
    checkpoints: Vec<Checkpoint>,
}

/// Parse from bit `start` until at least bit `stop`, into the buffers of `block`.
fn parse_block(d: &[u8], start: u64, stop: u64, mut block: Block) -> Block {
    let Block { residuals, checkpoints, .. } = &mut block;
    residuals.clear();
    checkpoints.clear();
    // Camera streams take about 8 to 14 bits a sample.
    let expected = ((stop - start) / 8) as usize + STEP;
    residuals.reserve(expected);
    checkpoints.reserve(expected / STEP + 2);
    let mut bits = Bits::new(d, start);
    let mut c0 = Chan { wbits: 4, run: 0 };
    let mut c1 = c0;
    loop {
        let pos = bits.pos();
        checkpoints.push(Checkpoint { pos, state: state(&c0, &c1), index: residuals.len() });
        // A cancelled block is merely short: the stitcher notices the cancel itself.
        if pos >= stop || cancel::is_cancelled() {
            break;
        }
        let at = residuals.len();
        residuals.resize(at + STEP, 0);
        for pair in residuals[at..].chunks_exact_mut(2) {
            pair[0] = bits.sample::<false>(d, &mut c0);
            pair[1] = bits.sample::<false>(d, &mut c1);
        }
    }
    block.start = start;
    block
}

/// A run of residuals of one row: `len` of them from `start` in a block, or in [`Rows::own`].
struct Segment {
    block: u32,
    start: u32,
    len: u32,
}

/// Stitched rows waiting for reconstruction. Two of these take turns, one being filled while the
/// other is reconstructed.
#[derive(Default)]
struct Rows {
    blocks: Vec<Arc<Block>>,
    own: Vec<i32>,
    segments: Vec<Segment>,
    /// For each row, the end of its segments.
    ends: Vec<usize>,
    copied: usize,
}

impl Rows {
    fn gather(&self, row: usize, out: &mut [i32]) {
        let first = if row == 0 { 0 } else { self.ends[row - 1] };
        let mut at = 0;
        for s in &self.segments[first..self.ends[row]] {
            let from = if s.block == OWN { &self.own } else { &self.blocks[s.block as usize].residuals };
            let (start, len) = (s.start as usize, s.len as usize);
            out[at..at + len].copy_from_slice(&from[start..start + len]);
            at += len;
        }
    }

    /// Empty the rows, keeping the buffers; the blocks nothing else holds go to `spare`.
    fn recycle(&mut self, spare: &mut Vec<Block>) {
        spare.extend(self.blocks.drain(..).filter_map(Arc::into_inner));
        self.own.clear();
        self.segments.clear();
        self.ends.clear();
        self.copied = 0;
    }

    /// The index of `block` in [`Rows::blocks`].
    fn hold(&mut self, block: &Arc<Block>) -> u32 {
        let found = self.blocks.iter().rposition(|b| Arc::ptr_eq(b, block));
        found.unwrap_or_else(|| {
            self.blocks.push(Arc::clone(block));
            self.blocks.len() - 1
        }) as u32
    }
}

/// A block and its first checkpoint the stitcher has not passed.
struct Cursor {
    block: Arc<Block>,
    next: usize,
}

struct Stitcher<'a> {
    d: &'a [u8],
    w: usize,
    h: usize,
    bits: Bits,
    ch: [Chan; 2],
    row: usize,
    limit: u64,
    /// Length of the last row in bits, to tell whether the next one fits in the parsed blocks.
    row_bits: u64,
    /// Blocks not yet passed, in stream order.
    live: Vec<Cursor>,
    /// The next position at which a checkpoint may match.
    frontier: u64,
}

impl<'a> Stitcher<'a> {
    fn new(d: &'a [u8], w: usize, h: usize) -> Self {
        Stitcher {
            d,
            w,
            h,
            bits: Bits::new(d, 0),
            ch: [Chan::default(); 2],
            row: 0,
            limit: bit_limit(d),
            row_bits: 16 * w as u64,
            live: Vec::new(),
            frontier: 0,
        }
    }

    /// Stitch into the empty `rows` the rows that the blocks cover. With `more` blocks to come,
    /// stop before a row that would run past the ones at hand.
    fn stitch(&mut self, blocks: Vec<Arc<Block>>, more: bool, mut rows: Rows) -> Result<Rows> {
        self.live.extend(blocks.into_iter().map(|block| Cursor { block, next: 0 }));
        self.frontier = self.bits.pos();
        let covered = self.live.last().and_then(|c| c.block.checkpoints.last()).map_or(0, |c| c.pos);
        while self.row < self.h {
            let start = self.bits.pos();
            if more && start + self.row_bits + self.row_bits / 4 > covered {
                break;
            }
            cancel::check()?;
            self.row(&mut rows);
            let end = self.bits.pos();
            // The pipelined decoder gives up on the same row.
            if end > self.limit {
                return Err(exhausted(self.row, self.h));
            }
            self.row_bits = end - start;
            self.row += 1;
            self.live.retain(|c| c.block.checkpoints.last().is_some_and(|last| last.pos >= end));
        }
        Ok(rows)
    }

    fn row(&mut self, rows: &mut Rows) {
        let (d, w) = (self.d, self.w);
        let mut own_from = rows.own.len();
        let push_own = |rows: &mut Rows, from: usize| {
            let len = (rows.own.len() - from) as u32;
            if len > 0 {
                rows.segments.push(Segment { block: OWN, start: from as u32, len });
            }
        };
        let [c0, c1] = &mut self.ch;
        rows.own.push(self.bits.sample::<true>(d, c0));
        if w > 1 {
            rows.own.push(self.bits.sample::<true>(d, c1));
        }
        let mut col = 2.min(w);
        while col < w {
            if self.bits.pos() >= self.frontier {
                if let Some((i, from, to)) = self.matching(col, w - col) {
                    push_own(rows, own_from);
                    let block = &self.live[i].block;
                    let (a, b) = (&block.checkpoints[from], &block.checkpoints[to]);
                    let len = b.index - a.index;
                    self.bits = Bits::new(d, b.pos);
                    self.ch[col & 1] = channel(b.state.next);
                    self.ch[(col & 1) ^ 1] = channel(b.state.other);
                    let held = rows.hold(block);
                    rows.segments.push(Segment { block: held, start: a.index as u32, len: len as u32 });
                    rows.copied += len;
                    own_from = rows.own.len();
                    col += len;
                    continue;
                }
            }
            rows.own.push(self.bits.sample::<false>(d, &mut self.ch[col & 1]));
            col += 1;
        }
        push_own(rows, own_from);
        rows.ends.push(rows.segments.len());
    }

    /// A block with a checkpoint at the current position and state, and the farthest of its
    /// checkpoints within `room` samples: `(live index, checkpoint, farther checkpoint)`. Also
    /// moves the frontier to the next position worth looking at.
    fn matching(&mut self, col: usize, room: usize) -> Option<(usize, usize, usize)> {
        let pos = self.bits.pos();
        let here = state(&self.ch[col & 1], &self.ch[(col & 1) ^ 1]);
        let mut frontier = u64::MAX;
        for (i, cursor) in self.live.iter_mut().enumerate() {
            if cursor.block.start > pos {
                frontier = frontier.min(cursor.block.start);
                break;
            }
            let checkpoints = &cursor.block.checkpoints;
            while checkpoints.get(cursor.next).is_some_and(|c| c.pos < pos) {
                cursor.next += 1;
            }
            if let Some(c) = checkpoints.get(cursor.next).filter(|c| c.pos == pos) {
                if c.state == here {
                    let from = cursor.next;
                    let fit = checkpoints[from + 1..].iter().take_while(|b| b.index - c.index <= room).count();
                    if fit > 0 {
                        cursor.next = from + fit;
                        self.frontier = checkpoints[from + fit].pos;
                        return Some((i, from, from + fit));
                    }
                }
                cursor.next += 1;
            }
            if let Some(c) = checkpoints.get(cursor.next) {
                frontier = frontier.min(c.pos);
            }
        }
        self.frontier = frontier;
        None
    }
}

/// Reconstruct `rows` into `out`, whose first `done` rows are final.
///
/// A sample depends on the one two columns to its left and the one two rows above, so each
/// pairing of a row parity with a column parity is a chain of its own. Reconstruction takes more
/// arithmetic than the other stages, so the four chains run side by side.
fn reconstruct(out: &mut [u16], w: usize, done: &mut usize, rows: &Rows, token: &Option<CancelToken>) {
    let count = rows.ends.len();
    if count == 0 {
        return;
    }
    let (above, below) = out.split_at_mut(*done * w);
    // The samples of one column parity in the row `back` rows above the new ones.
    let north = |back: usize, column: usize| -> Vec<u16> {
        match done.checked_sub(back) {
            Some(r) => above[r * w..(r + 1) * w].iter().skip(column).step_by(2).copied().collect(),
            None => vec![0; (w + 1 - column) / 2],
        }
    };
    let target = shared(&mut below[..count * w]);
    // Every chain stores its own samples and reads none of `target`.
    let run = |parity: usize, column: usize| chain(rows, target, w, parity, column, north(2 - parity, column));
    join(token, || join(token, || run(0, 0), || run(0, 1)), || join(token, || run(1, 0), || run(1, 1)));
    *done += count;
}

/// A buffer that several threads store into: the columns of two chains alternate, so it cannot
/// be split into exclusive slices.
fn shared(samples: &mut [u16]) -> &[AtomicU16] {
    // SAFETY: `AtomicU16` has the size, alignment and bit validity of `u16`, and the exclusive
    // borrow of `samples` lasts as long as the shared view, so no plain access can overlap it.
    unsafe { &*(samples as *mut [u16] as *const [AtomicU16]) }
}

/// The chain of one row parity (`parity`, `parity + 2`, ... of `rows`) and one column parity,
/// `north` holding its samples in the row two above the first.
///
/// Rows are taken two at a time, the lower one a sample behind the upper one, so that the two
/// can overlap in the processor.
fn chain(rows: &Rows, out: &[AtomicU16], w: usize, parity: usize, column: usize, mut north: Vec<u16>) {
    let len = north.len();
    let count = rows.ends.len();
    if len == 0 {
        return;
    }
    let (mut upper_codes, mut lower_codes) = (vec![0i32; w], vec![0i32; w]);
    let store = |row: usize, i: usize, v: i32| out[row * w + column + 2 * i].store(v as u16, Ordering::Relaxed);
    let mut row = parity;
    while row < count {
        if cancel::is_cancelled() {
            return;
        }
        rows.gather(row, &mut upper_codes);
        let codes = |from: &[i32], i: usize| from[column + 2 * i];
        let mut upper = Column::default();
        if row + 2 >= count {
            for (i, above) in north.iter_mut().enumerate() {
                let v = upper.step(codes(&upper_codes, i), i32::from(*above));
                store(row, i, v);
                *above = v as u16;
            }
            return;
        }
        rows.gather(row + 2, &mut lower_codes);
        let mut lower = Column::default();
        let mut behind = upper.step(codes(&upper_codes, 0), i32::from(north[0]));
        store(row, 0, behind);
        for i in 1..len {
            let v = upper.step(codes(&upper_codes, i), i32::from(north[i]));
            store(row, i, v);
            // `north` becomes the lower row, a sample behind where it is still read.
            let under = lower.step(codes(&lower_codes, i - 1), i32::from(behind as u16));
            store(row + 2, i - 1, under);
            north[i - 1] = under as u16;
            behind = v;
        }
        let under = lower.step(codes(&lower_codes, len - 1), i32::from(behind as u16));
        store(row + 2, len - 1, under);
        north[len - 1] = under as u16;
        row += 4;
    }
}

/// The prediction state of one column parity of a row.
#[derive(Default)]
struct Column {
    west: i32,
    nw: i32,
    smooth: i32,
}

impl Column {
    /// The next sample from its residual and the sample above it.
    #[inline(always)]
    fn step(&mut self, raw: i32, above: i32) -> i32 {
        let code = smoothed(raw, &mut self.smooth);
        self.west = code.wrapping_add(predict(self.west, above, self.nw));
        self.nw = above;
        self.west
    }
}

/// [`rayon::join`] with the decode's cancel token current in both halves, which may run on any
/// worker.
fn join<A: Send, B: Send>(
    token: &Option<CancelToken>,
    a: impl FnOnce() -> A + Send,
    b: impl FnOnce() -> B + Send,
) -> (A, B) {
    let (ta, tb) = (token.clone(), token.clone());
    rayon::join(
        move || {
            let _token = cancel::enter(ta);
            a()
        },
        move || {
            let _token = cancel::enter(tb);
            b()
        },
    )
}

/// Decode `h` rows of `w` samples from `d` on the current Rayon pool.
pub(super) fn decode<'a>(d: &'a [u8], out: &mut [u16], w: usize, h: usize, layout: Layout) -> Result<Outcome<'a>> {
    let token = cancel::current();
    // `join` from outside a pool moves to the global one once, here, rather than at every step.
    join(&token, || run(d, out, w, h, layout, &token), || ()).0
}

fn run<'a>(
    d: &'a [u8],
    out: &mut [u16],
    w: usize,
    h: usize,
    layout: Layout,
    token: &Option<CancelToken>,
) -> Result<Outcome<'a>> {
    let blocks = d.len().div_ceil(layout.block);
    let probe = PROBE_BLOCKS.min(layout.group);
    let groups = 1 + blocks.saturating_sub(probe).div_ceil(layout.group);
    // Parse a group, taking the buffers of finished blocks from `spare` as far as they go.
    let parse = |group: usize, spare: &mut Vec<Block>| -> Vec<Arc<Block>> {
        let first = |g: usize| if g == 0 { 0 } else { blocks.min(probe + (g - 1) * layout.group) };
        let jobs: Vec<(usize, Block)> =
            (first(group)..first(group + 1)).map(|k| (k, spare.pop().unwrap_or_default())).collect();
        flashraw_core::par::map(jobs, true, |(k, buffers)| {
            let stop = d.len().min((k + 1) * layout.block + layout.overlap);
            Arc::new(parse_block(d, 8 * (k * layout.block) as u64, 8 * stop as u64, buffers))
        })
    };

    let mut stitcher = Stitcher::new(d, w, h);
    let mut spare = Vec::new();
    let mut parsed = parse(0, &mut spare);
    let (mut pending, mut free) = (Rows::default(), Rows::default());
    let (mut done, mut copied) = (0, 0);
    let mut resume = false;
    for group in 0..groups {
        let more = group + 1 < groups;
        let blocks = std::mem::take(&mut parsed);
        let (next, (stitched, ())) = join(
            token,
            || if more { parse(group + 1, &mut spare) } else { Vec::new() },
            || {
                let into = std::mem::take(&mut free);
                join(token, || stitcher.stitch(blocks, more, into), || reconstruct(out, w, &mut done, &pending, token))
            },
        );
        cancel::check()?;
        parsed = next;
        // The rows just reconstructed are the next to be filled.
        free = std::mem::replace(&mut pending, stitched?);
        free.recycle(&mut spare);
        copied += pending.copied;
        if stitcher.row == h {
            break;
        }
        let samples = pending.ends.len() * w.saturating_sub(2);
        if (pending.copied as f64) < MIN_COVERAGE * samples as f64 {
            resume = true;
            break;
        }
    }
    reconstruct(out, w, &mut done, &pending, token);
    cancel::check()?;
    debug_assert_eq!(done, stitcher.row);
    if done == h {
        return Ok(Outcome::Complete { copied });
    }
    debug_assert!(resume, "the last group stitches every row");
    let entropy = Entropy { body: d, pos: stitcher.bits.pos(), limit: stitcher.limit, ch: stitcher.ch };
    Ok(Outcome::Resume { row: done, entropy })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flashraw_core::cancel::CancelToken;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        bits: u64,
    }

    impl BitWriter {
        /// Append the `len` leading bits of `word`.
        fn put(&mut self, word: u64, len: u32) {
            for i in 0..len {
                if self.bits % 8 == 0 {
                    self.bytes.push(0);
                }
                let bit = (word >> (63 - i)) as u8 & 1;
                *self.bytes.last_mut().unwrap() |= bit << (7 - self.bits % 8);
                self.bits += 1;
            }
        }
    }

    /// A stream like a camera's: magnitudes around `level`, flat stretches and a few spikes.
    /// The adaptation state is tracked by the decoder's own parser.
    fn encode(seed: u64, w: usize, h: usize, level: u64) -> Vec<u8> {
        let mut rng = Rng(seed | 1);
        let mut out = BitWriter::default();
        let mut ch = [Chan::default(); 2];
        for _ in 0..h {
            for col in 0..w {
                let r = rng.next();
                let magnitude = match r % 997 {
                    0 => 3000 + r % 20000,
                    1..=200 => (r >> 20) % 8,
                    _ => ((r >> 20) % (level + 1)) + ((r >> 40) % (level + 1)),
                } as u32;
                let edge = col < 2;
                let c = &mut ch[col & 1];
                let wb = if edge { 4 } else { c.wbits };
                // Sign and the two literal bits, then the high part in unary (or the escape).
                let head = (r >> 8) & 7;
                let (mut word, mut len) = (head << 61, 3);
                let high = u64::from(magnitude >> wb);
                let rem = u64::from(magnitude) & ((1 << wb) - 1);
                if high < 12 {
                    len += high as u32;
                    word |= 1 << (63 - len);
                    len += 1;
                    word |= rem << (64 - len - wb);
                    len += wb;
                } else {
                    len += 12;
                    word |= u64::from(magnitude) << (64 - len - 15);
                    len = 31;
                }
                let (_, used) = if edge { parse_word::<true>(word, c) } else { parse_word::<false>(word, c) };
                assert_eq!(used, len);
                out.put(word, len);
            }
        }
        out.bytes
    }

    fn sequential(body: &[u8], w: usize, h: usize) -> (std::result::Result<(), String>, Vec<u16>) {
        let mut out = vec![0u16; w * h];
        let r = super::super::decode(body, &mut out, w, h, false).map_err(|e| e.to_string());
        (r, out)
    }

    /// The split decode as `fast::decode` runs it, with the share of samples taken from blocks
    /// (`None` when it handed over to the pipeline).
    fn split(body: &[u8], w: usize, h: usize, layout: Layout) -> (std::result::Result<(), String>, Vec<u16>) {
        let mut out = vec![0u16; w * h];
        let ent = Entropy { body, pos: 0, limit: bit_limit(body), ch: [Chan::default(); 2] };
        let r = parallel_decode(ent, &mut out, w, h, Some(layout)).map_err(|e| e.to_string());
        (r, out)
    }

    fn coverage(body: &[u8], w: usize, h: usize, layout: Layout) -> Option<f64> {
        let mut out = vec![0u16; w * h];
        match decode(body, &mut out, w, h, layout).unwrap() {
            Outcome::Complete { copied } => Some(copied as f64 / (w * h) as f64),
            Outcome::Resume { .. } => None,
        }
    }

    const LAYOUTS: [Layout; 4] = [
        Layout { block: 4096, overlap: 1024, group: 8 },
        Layout { block: 1024, overlap: 512, group: 3 },
        Layout { block: 3000, overlap: 0, group: 1 },
        Layout { block: 1 << 20, overlap: 0, group: 8 },
    ];

    #[test]
    fn split_streams_decode_like_the_sequential_decoder() {
        // Rows as wide as a camera's give the blocks room to fall into step; narrow and odd ones
        // exercise the stitching.
        for (seed, w, h, level) in [(1, 2400, 120, 40), (2, 2001, 101, 900), (3, 641, 201, 6), (4, 322, 333, 40)] {
            let body = encode(seed, w, h, level);
            let (r, want) = sequential(&body, w, h);
            assert_eq!(r, Ok(()));
            for (i, &layout) in LAYOUTS.iter().enumerate() {
                let (r, got) = split(&body, w, h, layout);
                assert_eq!(r, Ok(()), "{w}x{h} layout {i}");
                assert!(got == want, "{w}x{h} level {level} layout {i}");
            }
            // The blocks really are used: most samples of wide rows come from them.
            if w > 2000 {
                let share = coverage(&body, w, h, LAYOUTS[0]);
                assert!(share.is_some_and(|s| s > 0.5), "{w}x{h} level {level}: {share:?}");
            }
        }
    }

    #[test]
    fn blocks_too_short_to_fall_into_step_hand_over_to_the_pipeline() {
        let (w, h) = (640, 300);
        let body = encode(7, w, h, 40);
        let layout = Layout { block: 24, overlap: 0, group: 64 };
        assert_eq!(coverage(&body, w, h, layout), None);
        let (r, got) = split(&body, w, h, layout);
        assert_eq!(r, Ok(()));
        assert!(got == sequential(&body, w, h).1);
    }

    /// Groups smaller than two rows hand over after the first row.
    #[test]
    fn the_pipeline_takes_over_at_any_row() {
        let (w, h) = (1200, 64);
        let body = encode(9, w, h, 900);
        for group in 1..24 {
            let layout = Layout { block: 255, overlap: 81, group };
            let (r, got) = split(&body, w, h, layout);
            assert_eq!(r, Ok(()));
            assert!(got == sequential(&body, w, h).1, "group {group}");
        }
    }

    #[test]
    fn damaged_streams_give_the_same_result_and_error() {
        let (w, h) = (1600, 60);
        let whole = encode(11, w, h, 30);
        let mut rng = Rng(99);
        let mut bodies: Vec<Vec<u8>> =
            [0, 1, 100, whole.len() / 3, whole.len() - 20, whole.len() - 1].map(|n| whole[..n].to_vec()).to_vec();
        for _ in 0..12 {
            let mut b = whole.clone();
            for _ in 0..1 + rng.next() % 40 {
                let at = rng.next() as usize % b.len();
                b[at] ^= 1 << (rng.next() % 8);
            }
            bodies.push(b);
        }
        // Noise, zeros and ones.
        bodies.push((0..60_000).map(|_| (rng.next() >> 32) as u8).collect());
        bodies.push(vec![0; 60_000]);
        bodies.push(vec![0xFF; 60_000]);
        for (i, body) in bodies.iter().enumerate() {
            let (want_r, want) = sequential(body, w, h);
            for &layout in &LAYOUTS[..3] {
                let (r, got) = split(body, w, h, layout);
                assert_eq!(r, want_r, "body {i}");
                if r.is_ok() {
                    assert!(got == want, "body {i}");
                }
            }
        }
    }

    /// The token must reach the pool: the caller of this test is not a pool worker.
    #[test]
    fn cancelling_stops_the_work() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static POLLS: AtomicUsize = AtomicUsize::new(0);
        let (w, h) = (2400, 400);
        let body = encode(5, w, h, 40);
        let token = CancelToken::with_poll(|| POLLS.fetch_add(1, Ordering::Relaxed) >= 40);
        let mut out = vec![0xFFFFu16; w * h];
        let layout = Layout { block: 4096, overlap: 1024, group: 4 };
        let r = cancel::scope(Some(&token), || decode(&body, &mut out, w, h, layout).map(|_| ()));
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        // It stopped: the end of the image was never reached.
        assert!(out[w * (h - 100)..].iter().all(|&v| v == 0xFFFF));
    }
}
