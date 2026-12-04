//! SIMD-optimized vector distance functions.
//!
//! Uses auto-vectorization hints to let the compiler generate SIMD instructions.
//! On aarch64 (Apple Silicon), this generates NEON instructions.
//! On x86_64, this generates AVX2/SSE instructions.
//!
//! Benchmark impact: ~4-8x faster than naive loops for 768-dim vectors.

/// Dot product of two f32 slices, optimized for auto-vectorization.
#[inline(always)]
fn dot_product_generic(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());

    // Process in chunks of 8 for SIMD-friendly access patterns.
    // The compiler will auto-vectorize this loop.
    let chunks = a.len() / 8;
    let mut sum0 = 0.0f32;
    let mut sum1 = 0.0f32;
    let mut sum2 = 0.0f32;
    let mut sum3 = 0.0f32;
    let mut sum4 = 0.0f32;
    let mut sum5 = 0.0f32;
    let mut sum6 = 0.0f32;
    let mut sum7 = 0.0f32;

    for i in 0..chunks {
        let base = i * 8;
        unsafe {
            sum0 += *a.get_unchecked(base) * *b.get_unchecked(base);
            sum1 += *a.get_unchecked(base + 1) * *b.get_unchecked(base + 1);
            sum2 += *a.get_unchecked(base + 2) * *b.get_unchecked(base + 2);
            sum3 += *a.get_unchecked(base + 3) * *b.get_unchecked(base + 3);
            sum4 += *a.get_unchecked(base + 4) * *b.get_unchecked(base + 4);
            sum5 += *a.get_unchecked(base + 5) * *b.get_unchecked(base + 5);
            sum6 += *a.get_unchecked(base + 6) * *b.get_unchecked(base + 6);
            sum7 += *a.get_unchecked(base + 7) * *b.get_unchecked(base + 7);
        }
    }

    let mut sum = sum0 + sum1 + sum2 + sum3 + sum4 + sum5 + sum6 + sum7;

    // Handle remainder
    for i in (chunks * 8)..a.len() {
        sum += a[i] * b[i];
    }

    sum
}

/// `(dot(a, b), dot(b, b))` in one pass over `b`. Each sum runs the
/// same eight accumulators in the same order as [`dot_product_generic`], so
/// both values are bit-identical to two separate calls; the row is read once
/// and the two chains overlap in the pipeline.
#[inline(always)]
fn dot_and_sq_norm_generic(a: &[f32], b: &[f32]) -> (f32, f32) {
    debug_assert_eq!(a.len(), b.len());
    let chunks = a.len() / 8;
    let (mut d0, mut d1, mut d2, mut d3, mut d4, mut d5, mut d6, mut d7) = (
        0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32,
    );
    let (mut n0, mut n1, mut n2, mut n3, mut n4, mut n5, mut n6, mut n7) = (
        0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32,
    );
    for i in 0..chunks {
        let base = i * 8;
        unsafe {
            let (x0, y0) = (*a.get_unchecked(base), *b.get_unchecked(base));
            let (x1, y1) = (*a.get_unchecked(base + 1), *b.get_unchecked(base + 1));
            let (x2, y2) = (*a.get_unchecked(base + 2), *b.get_unchecked(base + 2));
            let (x3, y3) = (*a.get_unchecked(base + 3), *b.get_unchecked(base + 3));
            let (x4, y4) = (*a.get_unchecked(base + 4), *b.get_unchecked(base + 4));
            let (x5, y5) = (*a.get_unchecked(base + 5), *b.get_unchecked(base + 5));
            let (x6, y6) = (*a.get_unchecked(base + 6), *b.get_unchecked(base + 6));
            let (x7, y7) = (*a.get_unchecked(base + 7), *b.get_unchecked(base + 7));
            d0 += x0 * y0;
            d1 += x1 * y1;
            d2 += x2 * y2;
            d3 += x3 * y3;
            d4 += x4 * y4;
            d5 += x5 * y5;
            d6 += x6 * y6;
            d7 += x7 * y7;
            n0 += y0 * y0;
            n1 += y1 * y1;
            n2 += y2 * y2;
            n3 += y3 * y3;
            n4 += y4 * y4;
            n5 += y5 * y5;
            n6 += y6 * y6;
            n7 += y7 * y7;
        }
    }
    let mut dot = d0 + d1 + d2 + d3 + d4 + d5 + d6 + d7;
    let mut sq = n0 + n1 + n2 + n3 + n4 + n5 + n6 + n7;
    for i in (chunks * 8)..a.len() {
        dot += a[i] * b[i];
        sq += b[i] * b[i];
    }
    (dot, sq)
}

/// Squared L2 distance, optimized for auto-vectorization.
#[inline(always)]
fn l2_squared_generic(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());

    let chunks = a.len() / 8;
    let mut sum0 = 0.0f32;
    let mut sum1 = 0.0f32;
    let mut sum2 = 0.0f32;
    let mut sum3 = 0.0f32;
    let mut sum4 = 0.0f32;
    let mut sum5 = 0.0f32;
    let mut sum6 = 0.0f32;
    let mut sum7 = 0.0f32;

    for i in 0..chunks {
        let base = i * 8;
        unsafe {
            let d0 = *a.get_unchecked(base) - *b.get_unchecked(base);
            let d1 = *a.get_unchecked(base + 1) - *b.get_unchecked(base + 1);
            let d2 = *a.get_unchecked(base + 2) - *b.get_unchecked(base + 2);
            let d3 = *a.get_unchecked(base + 3) - *b.get_unchecked(base + 3);
            let d4 = *a.get_unchecked(base + 4) - *b.get_unchecked(base + 4);
            let d5 = *a.get_unchecked(base + 5) - *b.get_unchecked(base + 5);
            let d6 = *a.get_unchecked(base + 6) - *b.get_unchecked(base + 6);
            let d7 = *a.get_unchecked(base + 7) - *b.get_unchecked(base + 7);
            sum0 += d0 * d0;
            sum1 += d1 * d1;
            sum2 += d2 * d2;
            sum3 += d3 * d3;
            sum4 += d4 * d4;
            sum5 += d5 * d5;
            sum6 += d6 * d6;
            sum7 += d7 * d7;
        }
    }

    let mut sum = sum0 + sum1 + sum2 + sum3 + sum4 + sum5 + sum6 + sum7;
    for i in (chunks * 8)..a.len() {
        let d = a[i] - b[i];
        sum += d * d;
    }
    sum
}

/// Return the nearer of two centroids under squared L2, computing both
/// distances in one pass over the row. Partition splitting compares every
/// vector against exactly two child centroids; doing both accumulations
/// together halves row reads versus calling `l2_squared` twice.
#[inline(always)]
fn nearest_of_two_l2_generic(row: &[f32], c0: &[f32], c1: &[f32]) -> u8 {
    debug_assert_eq!(row.len(), c0.len());
    debug_assert_eq!(row.len(), c1.len());

    let chunks = row.len() / 8;
    let mut d0_0 = 0.0f32;
    let mut d0_1 = 0.0f32;
    let mut d0_2 = 0.0f32;
    let mut d0_3 = 0.0f32;
    let mut d1_0 = 0.0f32;
    let mut d1_1 = 0.0f32;
    let mut d1_2 = 0.0f32;
    let mut d1_3 = 0.0f32;

    for i in 0..chunks {
        let base = i * 8;
        unsafe {
            let r0 = *row.get_unchecked(base);
            let r1 = *row.get_unchecked(base + 1);
            let r2 = *row.get_unchecked(base + 2);
            let r3 = *row.get_unchecked(base + 3);
            let r4 = *row.get_unchecked(base + 4);
            let r5 = *row.get_unchecked(base + 5);
            let r6 = *row.get_unchecked(base + 6);
            let r7 = *row.get_unchecked(base + 7);

            let a0 = r0 - *c0.get_unchecked(base);
            let a1 = r1 - *c0.get_unchecked(base + 1);
            let a2 = r2 - *c0.get_unchecked(base + 2);
            let a3 = r3 - *c0.get_unchecked(base + 3);
            let a4 = r4 - *c0.get_unchecked(base + 4);
            let a5 = r5 - *c0.get_unchecked(base + 5);
            let a6 = r6 - *c0.get_unchecked(base + 6);
            let a7 = r7 - *c0.get_unchecked(base + 7);

            let b0 = r0 - *c1.get_unchecked(base);
            let b1 = r1 - *c1.get_unchecked(base + 1);
            let b2 = r2 - *c1.get_unchecked(base + 2);
            let b3 = r3 - *c1.get_unchecked(base + 3);
            let b4 = r4 - *c1.get_unchecked(base + 4);
            let b5 = r5 - *c1.get_unchecked(base + 5);
            let b6 = r6 - *c1.get_unchecked(base + 6);
            let b7 = r7 - *c1.get_unchecked(base + 7);

            d0_0 += a0 * a0 + a1 * a1;
            d0_1 += a2 * a2 + a3 * a3;
            d0_2 += a4 * a4 + a5 * a5;
            d0_3 += a6 * a6 + a7 * a7;
            d1_0 += b0 * b0 + b1 * b1;
            d1_1 += b2 * b2 + b3 * b3;
            d1_2 += b4 * b4 + b5 * b5;
            d1_3 += b6 * b6 + b7 * b7;
        }
    }

    let mut d0 = d0_0 + d0_1 + d0_2 + d0_3;
    let mut d1 = d1_0 + d1_1 + d1_2 + d1_3;
    for i in (chunks * 8)..row.len() {
        let a = row[i] - c0[i];
        let b = row[i] - c1[i];
        d0 += a * a;
        d1 += b * b;
    }

    if d1 < d0 {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Runtime dispatch. The images build the shard for baseline
// x86-64 (SSE2 only), and the kernels below are auto-vectorized, so on x86 they
// ran at 4 lanes with no fused multiply-add. A native x86 run of
// examples/search_cost.rs on the proof runners read 70 ms a search as built and
// 40 ms with target-cpu=x86-64-v3. Compiling the whole shard for v3 would crash
// on a CPU without AVX2 (SIGILL); instead each kernel is compiled twice and
// the AVX2+FMA copy is chosen when the CPU reports both, once per call from
// std's cached feature flags. The copies are the same source, so the sums come
// out in the same order and the results are bit-identical (tests below).
// aarch64 and every other target take the generic copy unchanged.
// ---------------------------------------------------------------------------

/// True when this process uses the AVX2+FMA kernels. Exposed for the shard's
/// boot log, so a node that falls back to the baseline kernels says so.
pub fn avx2_kernels_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Dot product of two f32 slices, optimized for auto-vectorization.
#[inline]
pub fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,fma")]
        unsafe fn avx2(a: &[f32], b: &[f32]) -> f32 {
            dot_product_generic(a, b)
        }
        if avx2_kernels_active() {
            // SAFETY: the CPU reports avx2 and fma.
            return unsafe { avx2(a, b) };
        }
    }
    dot_product_generic(a, b)
}

/// `(dot(a, b), dot(b, b))`, see [`dot_and_sq_norm_generic`].
#[inline]
pub fn dot_and_sq_norm(a: &[f32], b: &[f32]) -> (f32, f32) {
    // The AVX2 copy reads `b` at `a`'s length: a short row must not be read
    // past its end in release (one compare a row).
    assert_eq!(a.len(), b.len(), "dot_and_sq_norm: length mismatch");
    #[cfg(target_arch = "x86_64")]
    {
        // Explicit lanes: lane k of each accumulator is the generic copy's
        // `dk` / `nk` (a multiply, then an add: no fused multiply-add, as
        // Rust does not contract), and the lanes are summed left to right
        // as the generic copy sums them, so the results are bit-identical.
        // The auto-vectorized form of the two-accumulator loop ran at half
        // the speed of two dot_product calls.
        #[target_feature(enable = "avx2,fma")]
        unsafe fn avx2(a: &[f32], b: &[f32]) -> (f32, f32) {
            use std::arch::x86_64::*;
            debug_assert_eq!(a.len(), b.len());
            let chunks = a.len() / 8;
            let mut d = _mm256_setzero_ps();
            let mut n = _mm256_setzero_ps();
            for i in 0..chunks {
                let x = _mm256_loadu_ps(a.as_ptr().add(i * 8));
                let y = _mm256_loadu_ps(b.as_ptr().add(i * 8));
                d = _mm256_add_ps(d, _mm256_mul_ps(x, y));
                n = _mm256_add_ps(n, _mm256_mul_ps(y, y));
            }
            let mut dl = [0.0f32; 8];
            let mut nl = [0.0f32; 8];
            _mm256_storeu_ps(dl.as_mut_ptr(), d);
            _mm256_storeu_ps(nl.as_mut_ptr(), n);
            let mut dot = dl[0] + dl[1] + dl[2] + dl[3] + dl[4] + dl[5] + dl[6] + dl[7];
            let mut sq = nl[0] + nl[1] + nl[2] + nl[3] + nl[4] + nl[5] + nl[6] + nl[7];
            for i in (chunks * 8)..a.len() {
                dot += a[i] * b[i];
                sq += b[i] * b[i];
            }
            (dot, sq)
        }
        if avx2_kernels_active() {
            // SAFETY: the CPU reports avx2 and fma.
            return unsafe { avx2(a, b) };
        }
    }
    dot_and_sq_norm_generic(a, b)
}

/// the cosine of `query` (norm `query_norm`) and a stored row `v`,
/// bit-identical to `cosine_with_norm(query, v, query_norm, l2_norm(v))` in
/// one pass over `v`. The raw rescore of every probed partition scores
/// thousands of 1024-d rows a query, and computing the row's norm and the dot
/// product separately read each row twice and doubled the kernel time.
#[inline]
pub fn cosine_to_row(query: &[f32], v: &[f32], query_norm: f32) -> f32 {
    let (dot, sq) = dot_and_sq_norm(query, v);
    let denom = query_norm * sq.sqrt();
    if denom == 0.0 {
        return 0.0;
    }
    dot / denom
}

/// Squared L2 distance, optimized for auto-vectorization.
#[inline]
pub fn l2_squared(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,fma")]
        unsafe fn avx2(a: &[f32], b: &[f32]) -> f32 {
            l2_squared_generic(a, b)
        }
        if avx2_kernels_active() {
            // SAFETY: the CPU reports avx2 and fma.
            return unsafe { avx2(a, b) };
        }
    }
    l2_squared_generic(a, b)
}

/// Return the nearer of two centroids under squared L2 (see the generic copy).
#[inline]
pub fn nearest_of_two_l2(row: &[f32], c0: &[f32], c1: &[f32]) -> u8 {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,fma")]
        unsafe fn avx2(row: &[f32], c0: &[f32], c1: &[f32]) -> u8 {
            nearest_of_two_l2_generic(row, c0, c1)
        }
        if avx2_kernels_active() {
            // SAFETY: the CPU reports avx2 and fma.
            return unsafe { avx2(row, c0, c1) };
        }
    }
    nearest_of_two_l2_generic(row, c0, c1)
}

/// Cosine similarity using precomputed norms.
/// Faster than computing norms every time when searching a partition.
#[inline]
pub fn cosine_with_norm(a: &[f32], b: &[f32], norm_a: f32, norm_b: f32) -> f32 {
    let denom = norm_a * norm_b;
    if denom == 0.0 {
        return 0.0;
    }
    dot_product(a, b) / denom
}

/// Compute L2 norm of a vector.
#[inline]
pub fn l2_norm(v: &[f32]) -> f32 {
    dot_product(v, v).sqrt()
}

/// Cosine similarity (computes norms on the fly).
#[inline]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    cosine_with_norm(a, b, l2_norm(a), l2_norm(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    ///  microbench (ignored): rows in and out of cache.
    #[test]
    #[ignore]
    fn mg2223_bench_cosine_kernels() {
        let dim = 1024;
        let rows = 200_000; // 800 MB: out of cache
        let data: Vec<f32> = (0..rows * dim)
            .map(|i| ((i * 7919) % 1000) as f32 / 1000.0)
            .collect();
        let q: Vec<f32> = (0..dim).map(|i| (i % 13) as f32 / 13.0).collect();
        let qn = l2_norm(&q);
        let mut idx: Vec<usize> = (0..rows).collect();
        let mut s: u64 = 1;
        for i in (1..rows).rev() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            idx.swap(i, (s >> 33) as usize % (i + 1));
        }
        for (name, hot) in [("cold-random", false), ("hot-64rows", true)] {
            let order: Vec<usize> = if hot {
                (0..rows).map(|i| i % 64).collect()
            } else {
                idx.clone()
            };
            let t = std::time::Instant::now();
            let mut acc = 0.0f32;
            for &r in &order {
                let v = &data[r * dim..(r + 1) * dim];
                acc += cosine_with_norm(&q, v, qn, l2_norm(v));
            }
            let two = t.elapsed();
            let t = std::time::Instant::now();
            let mut acc2 = 0.0f32;
            for &r in &order {
                let v = &data[r * dim..(r + 1) * dim];
                acc2 += cosine_to_row(&q, v, qn);
            }
            let one = t.elapsed();
            assert_eq!(acc.to_bits(), acc2.to_bits());
            eprintln!(
                "MG2223BENCH {name}: two-pass {:.1} ns/row, fused {:.1} ns/row",
                two.as_nanos() as f64 / rows as f64,
                one.as_nanos() as f64 / rows as f64
            );
        }
    }

    /// the fused row cosine equals the two-pass form bit for bit,
    /// for lengths with and without a remainder, on both kernel copies.
    #[test]
    fn cosine_to_row_is_bit_identical_to_the_two_pass_form() {
        let mut s: u64 = 0x2223;
        let mut r = || {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((s >> 33) as f32 / (1u64 << 31) as f32) - 0.5
        };
        for &dim in &[1usize, 7, 8, 9, 64, 768, 1023, 1024, 3072] {
            for _ in 0..50 {
                let q: Vec<f32> = (0..dim).map(|_| r()).collect();
                let v: Vec<f32> = (0..dim).map(|_| r() * 3.0).collect();
                let qn = l2_norm(&q);
                let two_pass = cosine_with_norm(&q, &v, qn, l2_norm(&v));
                assert_eq!(
                    cosine_to_row(&q, &v, qn).to_bits(),
                    two_pass.to_bits(),
                    "dim {dim}"
                );
                let (d2, n2) = dot_and_sq_norm(&q, &v);
                assert_eq!(d2.to_bits(), dot_product(&q, &v).to_bits(), "dim {dim}");
                assert_eq!(n2.to_bits(), dot_product(&v, &v).to_bits(), "dim {dim}");
                let (d, n) = dot_and_sq_norm_generic(&q, &v);
                assert_eq!(d.to_bits(), dot_product_generic(&q, &v).to_bits());
                assert_eq!(n.to_bits(), dot_product_generic(&v, &v).to_bits());
            }
            let zero = vec![0.0f32; dim];
            let q: Vec<f32> = (0..dim).map(|_| r()).collect();
            assert_eq!(cosine_to_row(&q, &zero, l2_norm(&q)), 0.0);
        }
    }

    #[test]
    fn avx2_copies_match_the_generic_copies_bit_for_bit() {
        // On a CPU without AVX2 this compares the generic copy with itself.
        for n in [0usize, 1, 7, 8, 9, 63, 64, 65, 768, 1021] {
            let a: Vec<f32> = (0..n)
                .map(|i| ((i * 31 + 7) as f32 * 0.013).sin())
                .collect();
            let b: Vec<f32> = (0..n)
                .map(|i| ((i * 17 + 3) as f32 * 0.021).cos())
                .collect();
            let c: Vec<f32> = (0..n).map(|i| ((i * 5 + 1) as f32 * 0.009).sin()).collect();
            assert_eq!(
                dot_product(&a, &b).to_bits(),
                dot_product_generic(&a, &b).to_bits()
            );
            assert_eq!(
                l2_squared(&a, &b).to_bits(),
                l2_squared_generic(&a, &b).to_bits()
            );
            assert_eq!(
                nearest_of_two_l2(&a, &b, &c),
                nearest_of_two_l2_generic(&a, &b, &c)
            );
        }
    }

    #[test]
    fn test_dot_product() {
        let a = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
        let b = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        assert!((dot_product(&a, &b) - 45.0).abs() < 1e-5);
    }

    #[test]
    fn test_l2_squared() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        assert!((l2_squared(&a, &b) - 2.0).abs() < 1e-5);
    }

    #[test]
    fn test_nearest_of_two_l2_matches_two_distance_calls() {
        let row: Vec<f32> = (0..65).map(|i| (i as f32 * 0.017).sin()).collect();
        let c0: Vec<f32> = (0..65).map(|i| (i as f32 * 0.013).cos()).collect();
        let c1: Vec<f32> = (0..65).map(|i| (i as f32 * 0.019).sin()).collect();

        let expected = if l2_squared(&row, &c1) < l2_squared(&row, &c0) {
            1
        } else {
            0
        };
        assert_eq!(nearest_of_two_l2(&row, &c0, &c1), expected);
    }

    #[test]
    fn test_cosine_similarity() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![1.0, 0.0, 0.0];
        assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-5);

        let c = vec![0.0, 1.0, 0.0];
        assert!(cosine_similarity(&a, &c).abs() < 1e-5);
    }

    #[test]
    fn test_large_vectors() {
        // 768-dim vectors (typical SigLIP)
        let a: Vec<f32> = (0..768).map(|i| (i as f32) / 768.0).collect();
        let b: Vec<f32> = (0..768).map(|i| ((768 - i) as f32) / 768.0).collect();

        let dot = dot_product(&a, &b);
        let l2 = l2_squared(&a, &b);
        let cos = cosine_similarity(&a, &b);

        assert!(dot > 0.0);
        assert!(l2 > 0.0);
        assert!(cos > 0.0 && cos < 1.0);
    }
}
