//! Reconstruction of two-phase horizontal difference prediction: within a row, each sample is
//! the previous sample of the same column parity plus its difference (wrapping 16-bit), so a
//! row is two interleaved inclusive prefix sums. Vector kernels add the lanes shifted by 2, 4
//! (and 8) positions, then the carry of the block before; every kernel gives the same values
//! as the scalar one.

/// `out[i] = carry[i % 2] + diffs[i % 2] + diffs[i % 2 + 2] + .. + diffs[i]` (wrapping), and
/// `carry` becomes the last two values of each phase. `diffs` and `out` have the same length.
pub(crate) fn prefix_pairs(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) {
    debug_assert_eq!(diffs.len(), out.len());
    let n = diffs.len().min(out.len());
    let done = vector(&diffs[..n], &mut out[..n], carry);
    scalar(&diffs[done..n], &mut out[done..n], carry);
}

/// The scalar kernel. After an odd length, `carry[0]` is still the last value of phase 0.
fn scalar(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) {
    let [mut a, mut b] = *carry;
    let mut pairs = out.chunks_exact_mut(2);
    let mut src = diffs.chunks_exact(2);
    for (o, d) in (&mut pairs).zip(&mut src) {
        a = a.wrapping_add(d[0] as u16);
        b = b.wrapping_add(d[1] as u16);
        o[0] = a;
        o[1] = b;
    }
    if let (Some(o), [d]) = (pairs.into_remainder().first_mut(), src.remainder()) {
        a = a.wrapping_add(*d as u16);
        *o = a;
    }
    *carry = [a, b];
}

/// Vector kernels over whole blocks; returns the samples done (a multiple of the block).
#[cfg(all(feature = "simd", target_arch = "aarch64"))]
fn vector(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) -> usize {
    use std::arch::aarch64::*;
    let n = diffs.len() / 8 * 8;
    // SAFETY: NEON is part of the aarch64 baseline; every load and store is inside the first
    // `n <= len` elements of its slice.
    unsafe {
        let zero = vdupq_n_u16(0);
        let c = [carry[0], carry[1], carry[0], carry[1], carry[0], carry[1], carry[0], carry[1]];
        let mut c = vld1q_u16(c.as_ptr());
        for i in (0..n).step_by(8) {
            let mut v = vld1q_u16(diffs.as_ptr().add(i).cast());
            v = vaddq_u16(v, vextq_u16(zero, v, 6));
            v = vaddq_u16(v, vextq_u16(zero, v, 4));
            v = vaddq_u16(v, c);
            vst1q_u16(out.as_mut_ptr().add(i), v);
            // The last pair, repeated.
            c = vreinterpretq_u16_u32(vdupq_laneq_u32(vreinterpretq_u32_u16(v), 3));
        }
        *carry = [vgetq_lane_u16(c, 0), vgetq_lane_u16(c, 1)];
    }
    n
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
fn vector(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) -> usize {
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2 (checked above).
        unsafe { avx2(diffs, out, carry) }
    } else {
        // SAFETY: SSE2 is part of the x86-64 baseline.
        unsafe { sse2(diffs, out, carry) }
    }
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
unsafe fn sse2(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) -> usize {
    use std::arch::x86_64::*;
    let n = diffs.len() / 8 * 8;
    // SAFETY: every load and store is inside the first `n <= len` elements of its slice.
    unsafe {
        let mut c = _mm_set1_epi32((carry[0] as u32 | (carry[1] as u32) << 16) as i32);
        for i in (0..n).step_by(8) {
            let mut v = _mm_loadu_si128(diffs.as_ptr().add(i).cast());
            v = _mm_add_epi16(v, _mm_slli_si128::<4>(v));
            v = _mm_add_epi16(v, _mm_slli_si128::<8>(v));
            v = _mm_add_epi16(v, c);
            _mm_storeu_si128(out.as_mut_ptr().add(i).cast(), v);
            c = _mm_shuffle_epi32::<0xFF>(v);
        }
        let last = _mm_cvtsi128_si32(c) as u32;
        *carry = [last as u16, (last >> 16) as u16];
    }
    n
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn avx2(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) -> usize {
    use std::arch::x86_64::*;
    let n = diffs.len() / 16 * 16;
    // SAFETY: every load and store is inside the first `n <= len` elements of its slice.
    unsafe {
        let mut c = _mm256_set1_epi32((carry[0] as u32 | (carry[1] as u32) << 16) as i32);
        for i in (0..n).step_by(16) {
            let mut v = _mm256_loadu_si256(diffs.as_ptr().add(i).cast());
            // Within each 128-bit half.
            v = _mm256_add_epi16(v, _mm256_slli_si256::<4>(v));
            v = _mm256_add_epi16(v, _mm256_slli_si256::<8>(v));
            // The low half's last pair into the high half.
            let low = _mm256_permute2x128_si256::<0x08>(v, v);
            v = _mm256_add_epi16(v, _mm256_shuffle_epi32::<0xFF>(low));
            v = _mm256_add_epi16(v, c);
            _mm256_storeu_si256(out.as_mut_ptr().add(i).cast(), v);
            // The last pair of the high half, in both halves.
            let high = _mm256_permute2x128_si256::<0x11>(v, v);
            c = _mm256_shuffle_epi32::<0xFF>(high);
        }
        let last = _mm256_cvtsi256_si32(c) as u32;
        *carry = [last as u16, (last >> 16) as u16];
    }
    n
}

#[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
fn vector(diffs: &[i16], out: &mut [u16], carry: &mut [u16; 2]) -> usize {
    use std::arch::wasm32::*;
    let n = diffs.len() / 8 * 8;
    let zero = u16x8_splat(0);
    let mut c = u32x4_splat(carry[0] as u32 | (carry[1] as u32) << 16);
    for i in (0..n).step_by(8) {
        // SAFETY: every load and store is inside the first `n <= len` elements of its slice.
        unsafe {
            let mut v = v128_load(diffs.as_ptr().add(i).cast());
            v = u16x8_add(v, i16x8_shuffle::<8, 8, 0, 1, 2, 3, 4, 5>(v, zero));
            v = u16x8_add(v, i16x8_shuffle::<8, 8, 8, 8, 0, 1, 2, 3>(v, zero));
            v = u16x8_add(v, c);
            v128_store(out.as_mut_ptr().add(i).cast(), v);
            c = i32x4_shuffle::<3, 3, 3, 3>(v, v);
        }
    }
    let last = u32x4_extract_lane::<0>(c);
    *carry = [last as u16, (last >> 16) as u16];
    n
}

#[cfg(not(all(
    feature = "simd",
    any(target_arch = "aarch64", target_arch = "x86_64", all(target_arch = "wasm32", target_feature = "simd128"))
)))]
fn vector(_: &[i16], _: &mut [u16], _: &mut [u16; 2]) -> usize {
    0
}

/// Interleave three planar rows into `out` (`out.len() == 3 * a.len()`).
pub fn interleave3(a: &[u16], b: &[u16], c: &[u16], out: &mut [u16]) {
    let n = a.len().min(b.len()).min(c.len()).min(out.len() / 3);
    #[cfg(all(feature = "simd", target_arch = "aarch64"))]
    let done = {
        use std::arch::aarch64::*;
        let done = n / 8 * 8;
        // SAFETY: NEON is part of the aarch64 baseline; the loads are inside the first `done`
        // elements of the rows and the stores inside the first `3 * done` of `out`.
        unsafe {
            for i in (0..done).step_by(8) {
                let v = uint16x8x3_t(
                    vld1q_u16(a.as_ptr().add(i)),
                    vld1q_u16(b.as_ptr().add(i)),
                    vld1q_u16(c.as_ptr().add(i)),
                );
                vst3q_u16(out.as_mut_ptr().add(3 * i), v);
            }
        }
        done
    };
    #[cfg(not(all(feature = "simd", target_arch = "aarch64")))]
    let done = 0;
    for ((o, (&a, &b)), &c) in
        out[3 * done..3 * n].chunks_exact_mut(3).zip(a[done..n].iter().zip(&b[done..n])).zip(&c[done..n])
    {
        o[0] = a;
        o[1] = b;
        o[2] = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kernel_matches_the_scalar_one() {
        let diffs: Vec<i16> = (0..1000u32).map(|i| (i.wrapping_mul(40503) >> 3) as i16).collect();
        for len in [0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 255, 1000] {
            for carry in [[0u16, 0], [1, 65535], [40000, 30000]] {
                let mut want = vec![0; len];
                let mut wc = carry;
                scalar(&diffs[..len], &mut want, &mut wc);
                let mut got = vec![0; len];
                let mut gc = carry;
                prefix_pairs(&diffs[..len], &mut got, &mut gc);
                assert_eq!((got, gc), (want.clone(), wc), "length {len}");
                #[cfg(all(feature = "simd", target_arch = "x86_64"))]
                {
                    let mut got = vec![0; len];
                    let mut gc = carry;
                    // SAFETY: SSE2 is part of the x86-64 baseline.
                    let done = unsafe { sse2(&diffs[..len], &mut got, &mut gc) };
                    scalar(&diffs[done..len], &mut got[done..], &mut gc);
                    assert_eq!((got, gc), (want, wc), "sse2 length {len}");
                }
            }
        }
    }

    #[test]
    fn rows_interleave() {
        let a: Vec<u16> = (0..37).collect();
        let b: Vec<u16> = (100..137).collect();
        let c: Vec<u16> = (200..237).collect();
        let mut out = vec![0; 37 * 3];
        interleave3(&a, &b, &c, &mut out);
        assert!(out.chunks(3).enumerate().all(|(i, p)| p == [a[i], b[i], c[i]]));
    }
}
