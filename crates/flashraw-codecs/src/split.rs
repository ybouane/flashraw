//! Decoding one prefix-coded stream in parallel and with several lanes per core.
//!
//! A code whose tokens are no longer than 57 bits can be read at any bit position with one
//! 8-byte load. Two tools build on that:
//!
//! * [`synchronize`] finds a token boundary near any position without decoding the stream
//!   before it. The first boundary at or after a position lies within the longest token of
//!   it, so every one of those positions is a candidate; the candidates are advanced token by
//!   token (always the lowest first, merging candidates that land on the same bit) until one
//!   is left. The true candidate is among them and merges with the others, so the survivor is
//!   on the true path (P. Johnson, D. Jones, "Parallelising Huffman decoding and x86
//!   disassembly by synchronising non-self-synchronising prefix codes", 2022). Codes that
//!   cannot synchronise (for example all token lengths even) fail after a bounded number of
//!   steps, and the stream is then split in fewer places.
//! * [`decode_group`] decodes `N` fragments at once on one core, interleaving their lookups
//!   and bit positions so that an out-of-order core works on `N` independent chains
//!   (F. Giesen, "Entropy decoding in Oodle Data: x86-64 6-stream Huffman decoders", 2023).

/// A prefix code read at a bit position: [`TokenCode::token`] decodes the token whose first
/// bit is the top bit of `window`.
pub(crate) trait TokenCode: Sync {
    type Value: Copy + Default + Send + Sync;
    /// Upper bound of a token's length in bits (at most 57).
    const MAX_BITS: u32;
    /// The value and length of the token at the top of `window` (whose lowest 7 bits may be
    /// zero fill); `None` for a pattern that is no token.
    fn token(&self, window: u64) -> Option<(Self::Value, u32)>;
}

/// The 64 bits of `data` from bit `pos` on, most significant bit first (zero past the end).
/// The top 57 bits are always valid data or past-the-end zeros.
#[inline(always)]
pub(crate) fn window(data: &[u8], pos: u64) -> u64 {
    let at = (pos >> 3) as usize;
    let word = match data.get(at..at + 8) {
        Some(b) => u64::from_be_bytes(b.try_into().expect("eight bytes")),
        None => tail(data, at),
    };
    word << (pos & 7)
}

#[cold]
#[inline(never)]
fn tail(data: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    if let Some(rest) = data.get(at..) {
        let n = rest.len().min(8);
        b[..n].copy_from_slice(&rest[..n]);
    }
    u64::from_be_bytes(b)
}

/// Candidate steps tried before a split point is given up.
const SYNC_STEPS: u32 = 4096;

/// A token boundary at or after bit `from` that every possible path from the candidates
/// there reaches, hence the true one; `None` when they do not merge in time.
pub(crate) fn synchronize<C: TokenCode>(code: &C, data: &[u8], from: u64) -> Option<u64> {
    debug_assert!(C::MAX_BITS <= 57);
    let mut base = from;
    // Bit `i` set: position `base + i` is a candidate.
    let mut candidates: u64 = (1u64 << C::MAX_BITS) - 1;
    for _ in 0..SYNC_STEPS {
        let lowest = candidates.trailing_zeros();
        base += lowest as u64;
        candidates >>= lowest;
        if candidates == 1 {
            return Some(base);
        }
        candidates &= !1;
        if let Some((_, len)) = code.token(window(data, base)) {
            candidates |= 1 << len;
        }
        if candidates == 0 {
            return None;
        }
    }
    None
}

/// A part of a stream to decode: from the token boundary `start` to the boundary `end` of the
/// next part, or (`last`) to the end of the stream's `end` bits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fragment<'a> {
    pub data: &'a [u8],
    pub start: u64,
    pub end: u64,
    pub last: bool,
    /// Expected number of tokens (sizes the output).
    pub expect: usize,
}

/// What decoding a fragment gave.
#[derive(Debug, Default)]
pub(crate) struct Decoded<V> {
    pub values: Vec<V>,
    /// The fragment stopped early: an invalid token, or the next token runs past the end of
    /// the stream. `values` holds the tokens before it.
    pub stopped: Option<Stop>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Invalid,
    /// The stream ends inside the next token.
    Truncated,
    /// A fragment that is not last did not end on the next one's boundary.
    Misaligned,
}

struct Lane<'a, V> {
    f: Fragment<'a>,
    pos: u64,
    /// Positions below this can be read with an unchecked 8-byte load and a whole token fits
    /// before `f.end`.
    fast_end: u64,
    out: Vec<V>,
    len: usize,
    stopped: Option<Stop>,
}

impl<'a, V: Copy + Default> Lane<'a, V> {
    fn new<C: TokenCode<Value = V>>(f: Fragment<'a>) -> Self {
        let in_data = (f.data.len().saturating_sub(8) as u64) * 8;
        let fast_end = f.end.min(in_data).saturating_sub(C::MAX_BITS as u64);
        let cap = f.expect + f.expect / 16 + 64;
        Lane { f, pos: f.start, fast_end, out: vec![V::default(); cap], len: 0, stopped: None }
    }

    /// Tokens that surely fit before `fast_end` and in the output without checks.
    #[inline(always)]
    fn batch<C: TokenCode<Value = V>>(&self) -> usize {
        let bits = self.fast_end.saturating_sub(self.pos);
        ((bits / C::MAX_BITS as u64) as usize).min(self.out.len() - self.len)
    }

    fn grow(&mut self) {
        let more = self.out.len() / 4 + 256;
        self.out.resize(self.out.len() + more, V::default());
    }

    /// The rest of the fragment: alone with unchecked loads while a batch fits (other lanes
    /// may have ended long before), then one checked token at a time.
    fn finish<C: TokenCode<Value = V>>(mut self, code: &C) -> Decoded<V> {
        'fast: while self.stopped.is_none() {
            if self.len == self.out.len() {
                self.grow();
            }
            let rounds = self.batch::<C>();
            if rounds == 0 {
                break;
            }
            let data = self.f.data;
            for slot in &mut self.out[self.len..self.len + rounds] {
                let Some((value, bits)) = code.token(window(data, self.pos)) else { break 'fast };
                *slot = value;
                self.pos += bits as u64;
                self.len += 1;
            }
        }
        while self.stopped.is_none() && self.pos < self.f.end {
            let Some((value, len)) = code.token(window(self.f.data, self.pos)) else {
                self.stopped = Some(Stop::Invalid);
                break;
            };
            if self.pos + len as u64 > self.f.end {
                // The last part ends with the stream; the others on a boundary.
                self.stopped = Some(if self.f.last { Stop::Truncated } else { Stop::Misaligned });
                break;
            }
            if self.len == self.out.len() {
                self.grow();
            }
            self.out[self.len] = value;
            self.len += 1;
            self.pos += len as u64;
        }
        self.out.truncate(self.len);
        Decoded { values: self.out, stopped: self.stopped }
    }
}

/// One kernel per lane count, written out so that every lane's data pointer, position and
/// output stay in registers of their own.
macro_rules! lane_kernel {
    ($name:ident, $n:literal; $(($i:literal, $data:ident, $pos:ident, $out:ident, $value:ident, $bits:ident)),+) => {
        /// Up to `rounds` tokens of every lane (`rounds` at most each lane's
        /// [`Lane::batch`]); stops before a round with an invalid token.
        fn $name<C: TokenCode>(code: &C, lanes: &mut [Lane<'_, C::Value>; $n], rounds: usize) -> bool {
            $(
                let $data = lanes[$i].f.data.as_ptr();
                // SAFETY: `len + rounds <= out.len()`.
                let $out = unsafe { lanes[$i].out.as_mut_ptr().add(lanes[$i].len) };
                let mut $pos = lanes[$i].pos;
            )+
            let mut done = 0;
            while done < rounds {
                $(
                    // SAFETY: a lane advances by at most `MAX_BITS` per round and
                    // `rounds * MAX_BITS <= fast_end - pos`, with `fast_end <= (data.len() - 8) * 8`:
                    // the eight bytes at `pos / 8` are in the lane's data.
                    let word = u64::from_be(unsafe { $data.add(($pos >> 3) as usize).cast::<u64>().read_unaligned() });
                    let Some(($value, $bits)) = code.token(word << ($pos & 7)) else { break };
                )+
                $(
                    // SAFETY: `done < rounds <= out.len() - len`.
                    unsafe { $out.add(done).write($value) };
                    $pos += $bits as u64;
                )+
                done += 1;
            }
            $(
                lanes[$i].pos = $pos;
                lanes[$i].len += done;
            )+
            done == rounds
        }
    };
}

lane_kernel!(kernel1, 1; (0, d0, p0, o0, v0, b0));
lane_kernel!(kernel2, 2; (0, d0, p0, o0, v0, b0), (1, d1, p1, o1, v1, b1));
lane_kernel!(kernel4, 4; (0, d0, p0, o0, v0, b0), (1, d1, p1, o1, v1, b1), (2, d2, p2, o2, v2, b2), (3, d3, p3, o3, v3, b3));
lane_kernel!(
    kernel6, 6; (0, d0, p0, o0, v0, b0), (1, d1, p1, o1, v1, b1), (2, d2, p2, o2, v2, b2), (3, d3, p3, o3, v3, b3),
    (4, d4, p4, o4, v4, b4), (5, d5, p5, o5, v5, b5)
);
lane_kernel!(
    kernel8, 8; (0, d0, p0, o0, v0, b0), (1, d1, p1, o1, v1, b1), (2, d2, p2, o2, v2, b2), (3, d3, p3, o3, v3, b3),
    (4, d4, p4, o4, v4, b4), (5, d5, p5, o5, v5, b5), (6, d6, p6, o6, v6, b6), (7, d7, p7, o7, v7, b7)
);

/// Run rounds of `N` lanes until one of them has to leave (its batch is empty) or meets an
/// invalid token; returns which.
fn run_rounds<C: TokenCode, const N: usize>(
    code: &C,
    lanes: &mut [Lane<'_, C::Value>],
    kernel: impl Fn(&C, &mut [Lane<'_, C::Value>; N], usize) -> bool,
) -> usize {
    let lanes: &mut [Lane<'_, C::Value>; N] = lanes.try_into().expect("N lanes");
    loop {
        let mut rounds = usize::MAX;
        for (i, lane) in lanes.iter_mut().enumerate() {
            if lane.len == lane.out.len() {
                lane.grow();
            }
            let batch = lane.batch::<C>();
            if batch == 0 {
                return i;
            }
            rounds = rounds.min(batch);
        }
        if !kernel(code, lanes, rounds) {
            // The lane with the invalid token: the checked loop will stop there.
            let bad = lanes.iter().position(|l| code.token(window(l.f.data, l.pos)).is_none());
            return bad.unwrap_or(0);
        }
    }
}

/// Decode `fragments` with `lanes` interleaved lanes (1, 2, 4, 6 or 8), each lane taking the
/// next fragment when it finishes one. Each result is the same as decoding its fragment alone.
pub(crate) fn decode_group<C: TokenCode>(code: &C, fragments: &[Fragment<'_>], lanes: usize) -> Vec<Decoded<C::Value>> {
    let mut out: Vec<Decoded<C::Value>> = (0..fragments.len()).map(|_| Decoded::default()).collect();
    let mut next = 0;
    let mut active: Vec<Lane<'_, C::Value>> = Vec::new();
    let mut owner: Vec<usize> = Vec::new();
    while next < fragments.len() && active.len() < lanes.clamp(1, 8) {
        active.push(Lane::new::<C>(fragments[next]));
        owner.push(next);
        next += 1;
    }
    while !active.is_empty() {
        // The widest kernel for the lanes there are.
        let n = match active.len() {
            8.. => 8,
            6.. => 6,
            4.. => 4,
            2.. => 2,
            _ => 1,
        };
        let head = &mut active[..n];
        let leaving = match n {
            8 => run_rounds(code, head, kernel8),
            6 => run_rounds(code, head, kernel6),
            4 => run_rounds(code, head, kernel4),
            2 => run_rounds(code, head, kernel2),
            _ => run_rounds(code, head, kernel1),
        };
        // Finish that lane alone and give its place to the next fragment, or close the gap.
        let lane = if next < fragments.len() {
            let lane = std::mem::replace(&mut active[leaving], Lane::new::<C>(fragments[next]));
            let at = std::mem::replace(&mut owner[leaving], next);
            next += 1;
            (lane, at)
        } else {
            (active.swap_remove(leaving), owner.swap_remove(leaving))
        };
        out[lane.1] = lane.0.finish(code);
        if flashraw_core::cancel::is_cancelled() {
            break;
        }
    }
    out
}

/// The token boundaries that cut a stream of `data` (`bits` long) into at most `pieces`
/// parts of about equal size: bit 0 and those found. Fewer when synchronisation fails.
pub(crate) fn split_points<C: TokenCode>(code: &C, data: &[u8], bits: u64, pieces: usize) -> Vec<u64> {
    let mut out = vec![0u64];
    for k in 1..pieces as u64 {
        let target = bits / pieces as u64 * k;
        let last = *out.last().expect("bit 0");
        if target <= last {
            continue;
        }
        if let Some(p) = synchronize(code, data, target) {
            if p > last && p < bits {
                out.push(p);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokens: a unary length prefix (up to 4 ones then a zero) followed by that many raw bits.
    struct Gamma;

    impl TokenCode for Gamma {
        type Value = u16;
        const MAX_BITS: u32 = 9;
        fn token(&self, w: u64) -> Option<(u16, u32)> {
            let k = w.leading_ones();
            if k > 4 {
                return None;
            }
            let v = if k == 0 { 0 } else { (w << (k + 1) >> (64 - k)) as u16 };
            Some(((k as u16) << 8 | v, 2 * k + 1))
        }
    }

    fn pack(tokens: &[(u32, u32)]) -> (Vec<u8>, u64) {
        let (mut out, mut bits) = (Vec::new(), 0u64);
        for &(k, v) in tokens {
            let len = 2 * k + 1;
            let word = (((1u32 << k) - 1) << (k + 1) | v) as u64;
            for b in (0..len).rev() {
                if bits % 8 == 0 {
                    out.push(0);
                }
                *out.last_mut().unwrap() |= (((word >> b) & 1) as u8) << (7 - bits % 8);
                bits += 1;
            }
        }
        (out, bits)
    }

    fn random_tokens(n: usize, seed: u64) -> Vec<(u32, u32)> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % 5) as u32;
                (k, ((x >> 20) as u32) & ((1 << k) - 1))
            })
            .collect()
    }

    fn sequential(data: &[u8], bits: u64) -> (Vec<u16>, Vec<u64>) {
        let (mut v, mut at, mut p) = (Vec::new(), Vec::new(), 0);
        while p < bits {
            let (value, len) = Gamma.token(window(data, p)).unwrap();
            at.push(p);
            v.push(value);
            p += len as u64;
        }
        (v, at)
    }

    #[test]
    fn synchronisation_lands_on_true_boundaries() {
        let (data, bits) = pack(&random_tokens(20_000, 7));
        let (_, at) = sequential(&data, bits);
        let mut found = 0;
        for from in (1..bits - 64).step_by(997) {
            if let Some(p) = synchronize(&Gamma, &data, from) {
                assert!(at.binary_search(&p).is_ok(), "{p} from {from} is not a boundary");
                assert!(p >= from);
                found += 1;
            }
        }
        assert!(found > 50);
    }

    #[test]
    fn fragments_and_lanes_match_a_sequential_decode() {
        for (n, seed) in [(5usize, 1u64), (300, 2), (50_000, 3)] {
            let (data, bits) = pack(&random_tokens(n, seed));
            let (want, _) = sequential(&data, bits);
            for pieces in [1usize, 2, 3, 4, 6, 8, 13] {
                let starts = split_points(&Gamma, &data, bits, pieces);
                let fragments: Vec<Fragment> = starts
                    .iter()
                    .enumerate()
                    .map(|(i, &s)| {
                        let last = i + 1 == starts.len();
                        let end = if last { bits } else { starts[i + 1] };
                        Fragment { data: &data, start: s, end, last, expect: n / starts.len() }
                    })
                    .collect();
                let got = decode_group(&Gamma, &fragments, pieces);
                assert!(got.iter().all(|d| d.stopped.is_none()), "{pieces}");
                assert_eq!(got.iter().flat_map(|d| d.values.clone()).collect::<Vec<_>>(), want, "{n} {pieces}");
            }
        }
    }

    #[test]
    fn damage_stops_a_lane_where_it_is() {
        let (mut data, bits) = pack(&random_tokens(4000, 9));
        let (want, at) = sequential(&data, bits);
        // A run of ones is no token.
        let k = at[1000];
        for b in k..k + 8 {
            data[(b / 8) as usize] |= 0x80 >> (b % 8);
        }
        let f = Fragment { data: &data, start: 0, end: bits, last: true, expect: 4000 };
        let d = decode_group(&Gamma, &[f], 1).remove(0);
        assert_eq!(d.stopped, Some(Stop::Invalid));
        assert_eq!(d.values, want[..1000]);
        // A stream cut inside a token.
        let cut = at[2000] + 1;
        let (data, _) = pack(&random_tokens(4000, 9));
        let f = Fragment { data: &data, start: 0, end: cut, last: true, expect: 10 };
        let d = decode_group(&Gamma, &[f], 1).remove(0);
        assert_eq!((d.values.len(), d.stopped.is_some()), (2000, want[2000] >> 8 != 0));
        // Four lanes of which one is damaged: the others are complete.
        let (mut data, bits) = pack(&random_tokens(4000, 11));
        let (want, at) = sequential(&data, bits);
        let starts = [0, at[1000], at[2000], at[3000]];
        let k = at[1500];
        for b in k..k + 8 {
            data[(b / 8) as usize] |= 0x80 >> (b % 8);
        }
        let f = |i: usize| Fragment {
            data: &data,
            start: starts[i],
            end: if i == 3 { bits } else { starts[i + 1] },
            last: i == 3,
            expect: 1000,
        };
        let got = decode_group(&Gamma, &[f(0), f(1), f(2), f(3)], 4);
        assert_eq!(got[0].values, want[..1000]);
        assert_eq!((got[1].stopped, &got[1].values[..]), (Some(Stop::Invalid), &want[1000..1500]));
        assert_eq!(got[3].values, want[3000..]);
    }
}
