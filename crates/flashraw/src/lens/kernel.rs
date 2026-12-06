//! The sums of the 4 x 4 filter (bicubic) on planar rows, with SIMD where the target has it
//! in its baseline: NEON (aarch64), SSE2 (x86-64) and WebAssembly SIMD128.
//!
//! Every form does the same operations in the same order, without fused multiply-adds, so
//! all targets give the same bits: the four rows are summed down each column, first row
//! first, and the column sums `s` are combined with the horizontal weights `w` as
//! `(s0 w0 + s2 w2) + (s1 w1 + s3 w3)`, the order of a four-lane horizontal sum.

/// `sum of wy[j] * wx[i] * data[start + j * stride + i]` over the 4 x 4 samples.
///
/// # Safety
/// `start + 3 * stride + 4 <= data.len()`.
#[inline(always)]
pub(super) unsafe fn sum_4x4(data: &[f32], start: usize, stride: usize, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
    debug_assert!(start + 3 * stride + 4 <= data.len());
    // SAFETY: the caller's bound covers the four rows of four samples.
    unsafe { imp::sum_4x4(data.as_ptr().add(start), stride, wx, wy) }
}

#[cfg(all(feature = "simd", target_arch = "aarch64"))]
mod imp {
    use core::arch::aarch64::{
        vadd_f32, vaddq_f32, vget_high_f32, vget_lane_f32, vget_low_f32, vld1q_f32, vmulq_f32, vmulq_n_f32, vpadd_f32,
    };

    #[inline(always)]
    pub(super) unsafe fn sum_4x4(rows: *const f32, stride: usize, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
        // SAFETY: NEON is part of aarch64; the caller covers the loads.
        unsafe {
            let mut columns = vmulq_n_f32(vld1q_f32(rows), wy[0]);
            for j in 1..4 {
                columns = vaddq_f32(columns, vmulq_n_f32(vld1q_f32(rows.add(j * stride)), wy[j]));
            }
            let products = vmulq_f32(columns, vld1q_f32(wx.as_ptr()));
            let halves = vadd_f32(vget_low_f32(products), vget_high_f32(products));
            vget_lane_f32::<0>(vpadd_f32(halves, halves))
        }
    }
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
mod imp {
    use core::arch::x86_64::{
        _mm_add_ps, _mm_add_ss, _mm_cvtss_f32, _mm_loadu_ps, _mm_movehl_ps, _mm_mul_ps, _mm_set1_ps, _mm_shuffle_ps,
    };

    #[inline(always)]
    pub(super) unsafe fn sum_4x4(rows: *const f32, stride: usize, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
        // SAFETY: SSE2 is part of x86-64; the caller covers the loads.
        unsafe {
            let mut columns = _mm_mul_ps(_mm_loadu_ps(rows), _mm_set1_ps(wy[0]));
            for j in 1..4 {
                columns = _mm_add_ps(columns, _mm_mul_ps(_mm_loadu_ps(rows.add(j * stride)), _mm_set1_ps(wy[j])));
            }
            let products = _mm_mul_ps(columns, _mm_loadu_ps(wx.as_ptr()));
            // [p0 + p2, p1 + p3, _, _], then their sum.
            let halves = _mm_add_ps(products, _mm_movehl_ps(products, products));
            _mm_cvtss_f32(_mm_add_ss(halves, _mm_shuffle_ps::<1>(halves, halves)))
        }
    }
}

#[cfg(all(feature = "simd", target_arch = "wasm32", target_feature = "simd128"))]
mod imp {
    use core::arch::wasm32::{f32x4_add, f32x4_extract_lane, f32x4_mul, f32x4_splat, i32x4_shuffle, v128, v128_load};

    #[inline(always)]
    pub(super) unsafe fn sum_4x4(rows: *const f32, stride: usize, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
        // SAFETY: the caller covers the loads, which need no alignment.
        unsafe {
            let load = |p: *const f32| v128_load(p.cast::<v128>());
            let mut columns = f32x4_mul(load(rows), f32x4_splat(wy[0]));
            for j in 1..4 {
                columns = f32x4_add(columns, f32x4_mul(load(rows.add(j * stride)), f32x4_splat(wy[j])));
            }
            let products = f32x4_mul(columns, load(wx.as_ptr()));
            let halves = f32x4_add(products, i32x4_shuffle::<2, 3, 0, 1>(products, products));
            f32x4_extract_lane::<0>(halves) + f32x4_extract_lane::<1>(halves)
        }
    }
}

#[cfg(not(all(
    feature = "simd",
    any(target_arch = "aarch64", target_arch = "x86_64", all(target_arch = "wasm32", target_feature = "simd128"))
)))]
mod imp {
    #[inline(always)]
    pub(super) unsafe fn sum_4x4(rows: *const f32, stride: usize, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
        // SAFETY: the caller covers the four rows of four samples.
        let at = |i: usize, j: usize| unsafe { *rows.add(j * stride + i) };
        super::scalar(at, wx, wy)
    }
}

/// The definition the SIMD forms follow.
#[cfg(any(
    test,
    not(all(
        feature = "simd",
        any(target_arch = "aarch64", target_arch = "x86_64", all(target_arch = "wasm32", target_feature = "simd128"))
    ))
))]
#[inline(always)]
fn scalar(at: impl Fn(usize, usize) -> f32, wx: &[f32; 4], wy: &[f32; 4]) -> f32 {
    let products: [f32; 4] = std::array::from_fn(|i| {
        let column = at(i, 0) * wy[0] + at(i, 1) * wy[1] + at(i, 2) * wy[2] + at(i, 3) * wy[3];
        column * wx[i]
    });
    (products[0] + products[2]) + (products[1] + products[3])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_gives_the_bits_of_the_definition() {
        let data: Vec<f32> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 7) as f32 / 3.0e7 - 0.1).collect();
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(48_271).wrapping_add(11);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 1.4 - 0.2
        };
        for k in 0..5000usize {
            let stride = 4 + k % 61;
            let start = (k * 37) % (data.len() - 3 * stride - 4);
            let wx: [f32; 4] = std::array::from_fn(|_| next());
            let wy: [f32; 4] = std::array::from_fn(|_| next());
            let want = scalar(|i, j| data[start + j * stride + i], &wx, &wy);
            // SAFETY: `start` leaves room for the four rows.
            let got = unsafe { sum_4x4(&data, start, stride, &wx, &wy) };
            assert_eq!(got.to_bits(), want.to_bits(), "{k}: {got} {want}");
        }
    }
}
