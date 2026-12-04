//! RaBitQ — Randomized Binary Quantization for memory-efficient ANN.
//!
//! Compresses vectors to 1 bit per dimension + 2 scalar corrections.
//! At 1024d: 128 bytes (binary) + 8 bytes (corrections) = 136 bytes/vec.
//!
//! Key advantages over PQ:
//! - No training phase (random rotation is fixed at construction)
//! - Distance computation via one table lookup per code byte
//! - Better accuracy at high dimensions (no subspace decomposition)
//!
//! Algorithm:
//! 1. Apply random rotation R = D₁ · WHT · D₂ (sign flips + Walsh-Hadamard)
//! 2. Binary encode: b = sign(R·x), store as packed bits
//! 3. Store corrections: (||x||², sum(R·x)) per vector. sum(R·x) is kept for
//!    the persisted format; the estimator does not read it.
//! 4. Distance: ||x|| · <sign(R·x), R·q> / sqrt(2·D/π), asymmetric: the
//!    query keeps full precision.

use ndarray::Array2;
use rand::Rng;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;

/// RaBitQ codebook — holds the random rotation parameters.
#[derive(Clone)]
pub struct RaBitQCodebook {
    pub dim: usize,
    /// Padded dimension (next power of 2)
    padded_dim: usize,
    /// Random sign flips before WHT (padded_dim values of +1/-1)
    signs_pre: Vec<f32>,
    /// Random sign flips after WHT
    signs_post: Vec<f32>,
}

/// Per-vector RaBitQ encoding.
/// Stored per-partition alongside point_ids.
#[derive(Clone)]
pub struct RaBitQCodes {
    /// Packed binary codes: n × (padded_dim / 8) bytes
    pub bits: Vec<u8>,
    /// Per-vector squared norms: ||x||²
    pub norms_sq: Vec<f32>,
    /// Per-vector sum of rotated components: Σ(R·x)
    pub rotated_sums: Vec<f32>,
    pub n: usize,
    pub bytes_per_vec: usize,
}

impl RaBitQCodebook {
    pub fn new(dim: usize) -> Self {
        // padded_dim must be a power of two (for the Walsh-Hadamard Transform)
        // AND at least 8: binary codes are packed into bytes (padded_dim / 8),
        // so dims < 8 would yield bytes_per_vec == 0 and panic on encode.
        let padded_dim = dim.next_power_of_two().max(8);
        let mut rng = ChaCha8Rng::seed_from_u64(0x5241_4249_5451_0001);

        let signs_pre: Vec<f32> = (0..padded_dim)
            .map(|_| if rng.gen_bool(0.5) { 1.0 } else { -1.0 })
            .collect();
        let signs_post: Vec<f32> = (0..padded_dim)
            .map(|_| if rng.gen_bool(0.5) { 1.0 } else { -1.0 })
            .collect();

        RaBitQCodebook {
            dim,
            padded_dim,
            signs_pre,
            signs_post,
        }
    }

    /// Plan 4.2: true when `other` encodes every vector to the same
    /// codes as `self` (same dimension, padding and both sign vectors). A
    /// flush reuses codes computed off the write lock only under this test.
    pub fn same_rotation(&self, other: &RaBitQCodebook) -> bool {
        self.dim == other.dim
            && self.padded_dim == other.padded_dim
            && self.signs_pre == other.signs_pre
            && self.signs_post == other.signs_post
    }

    /// Apply the random rotation R = D_post · WHT · D_pre to a vector.
    /// Returns the rotated vector (padded_dim length).
    fn rotate(&self, v: &[f32]) -> Vec<f32> {
        let mut buf = vec![0.0f32; self.padded_dim];
        for (i, &val) in v.iter().enumerate() {
            buf[i] = val * self.signs_pre[i];
        }
        // Zero-pad remaining dimensions (already zeros)

        // In-place Walsh-Hadamard Transform (unnormalized)
        fwht_inplace(&mut buf);

        // Normalize by 1/sqrt(padded_dim) and apply post sign flips
        let scale = 1.0 / (self.padded_dim as f32).sqrt();
        for i in 0..self.padded_dim {
            buf[i] *= scale * self.signs_post[i];
        }
        buf
    }

    /// Encode a batch of vectors into RaBitQ codes.
    pub fn encode(&self, vectors: &Array2<f32>) -> RaBitQCodes {
        let n = vectors.nrows();
        let bytes_per_vec = self.padded_dim / 8;
        let mut bits = vec![0u8; n * bytes_per_vec];
        let mut norms_sq = Vec::with_capacity(n);
        let mut rotated_sums = Vec::with_capacity(n);

        for row in 0..n {
            let v = vectors.row(row);
            let v_slice = v.as_slice().unwrap();

            // Squared norm of original vector
            let norm_sq: f32 = v_slice.iter().map(|&x| x * x).sum();
            norms_sq.push(norm_sq);

            // Rotate
            let rotated = self.rotate(v_slice);

            // Sum of rotated components (for correction)
            let rsum: f32 = rotated.iter().sum();
            rotated_sums.push(rsum);

            // Pack binary codes (sign bits)
            let offset = row * bytes_per_vec;
            for (i, &val) in rotated.iter().enumerate() {
                if val >= 0.0 {
                    bits[offset + i / 8] |= 1 << (i % 8);
                }
            }
        }

        RaBitQCodes {
            bits,
            norms_sq,
            rotated_sums,
            n,
            bytes_per_vec,
        }
    }

    /// Build a distance estimator for a query vector.
    ///
    /// the estimate is ASYMMETRIC. The data side stays 1 bit per
    /// dimension; the query side keeps its rotation at 4 bits per dimension
    /// (`QUERY_BITS` bit planes), so a vector's estimate is `QUERY_BITS + 1`
    /// byte-wise popcounts over its code. 4 bits is the RaBitQ paper's query
    /// precision: its rounding error is a few percent of the 1-bit error.
    /// Measured on 20k codes per query on this build: 252 us at 768 dims and
    /// 112 us at 64, against 100 us and 42 us for the symmetric popcount it
    /// replaced (whose ranking was wrong, see `estimate_ip`).
    pub fn query_state(&self, query: &[f32]) -> RaBitQQueryState {
        let norm_sq: f32 = query.iter().map(|&x| x * x).sum();
        let rotated = self.rotate(query);
        RaBitQQueryState::from_rotated(norm_sq, &rotated)
    }
}

/// Plan 4.2: the code's set bits and its plane-weighted overlap with
/// the query planes, 32 bytes at a time. Per byte the popcount is two nibble
/// lookups with `vpshufb`; `vpsadbw` adds the eight bytes of each 64-bit lane
/// so no byte counter can overflow. Five popcounts per 32 bytes (the code and
/// the `QUERY_BITS` planes) replace 4 x 5 scalar POPCNTs, and the code is
/// loaded once for all five. Integer arithmetic: the results equal
/// [`popcount_and`]'s exactly.
///
/// # Safety
/// The CPU must support AVX2; `code.len()` must be a multiple of 32 and
/// `planes.len()` must be `QUERY_BITS * code.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn popcounts_avx2(code: &[u8], planes: &[u8]) -> (u32, u32) {
    use std::arch::x86_64::*;
    let bpv = code.len();
    let lut = _mm256_setr_epi8(
        0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3,
        3, 4,
    );
    let low = _mm256_set1_epi8(0x0f);
    let zero = _mm256_setzero_si256();
    let count = |v: __m256i| -> __m256i {
        let lo = _mm256_shuffle_epi8(lut, _mm256_and_si256(v, low));
        let hi = _mm256_shuffle_epi8(lut, _mm256_and_si256(_mm256_srli_epi16(v, 4), low));
        _mm256_sad_epu8(_mm256_add_epi8(lo, hi), zero)
    };
    let mut set = zero;
    let mut acc = [zero; QUERY_BITS];
    let mut off = 0;
    while off < bpv {
        let x = _mm256_loadu_si256(code.as_ptr().add(off) as *const __m256i);
        set = _mm256_add_epi64(set, count(x));
        for (j, a) in acc.iter_mut().enumerate() {
            let y = _mm256_loadu_si256(planes.as_ptr().add(j * bpv + off) as *const __m256i);
            *a = _mm256_add_epi64(*a, count(_mm256_and_si256(x, y)));
        }
        off += 32;
    }
    let sum = |v: __m256i| -> u32 {
        let mut lanes = [0u64; 4];
        _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, v);
        lanes.iter().sum::<u64>() as u32
    };
    let mut weighted = 0u32;
    for (j, a) in acc.iter().enumerate() {
        weighted += sum(*a) << j;
    }
    (sum(set), weighted)
}

/// `popcount(a & b)` over two equal-length byte slices, eight bytes at a time.
#[inline(always)]
fn popcount_and(a: &[u8], b: &[u8]) -> u32 {
    let mut ca = a.chunks_exact(8);
    let mut cb = b.chunks_exact(8);
    let mut n = 0u32;
    for (x, y) in (&mut ca).zip(&mut cb) {
        let x = u64::from_le_bytes([x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7]]);
        let y = u64::from_le_bytes([y[0], y[1], y[2], y[3], y[4], y[5], y[6], y[7]]);
        n += (x & y).count_ones();
    }
    for (x, y) in ca.remainder().iter().zip(cb.remainder()) {
        n += (x & y).count_ones();
    }
    n
}

impl RaBitQQueryState {
    /// The query state for a query already rotated, `rotated.len()` a
    /// multiple of 8 (the padded power-of-two rotation above, or the
    /// range-read layout's dimension-exact one, `rangeread::packed`).
    pub fn from_rotated(norm_sq: f32, rotated: &[f32]) -> Self {
        let rotated_sum: f32 = rotated.iter().sum();

        // Scalar-quantize the rotated query: Rq_i ~ lo + delta * level_i with
        // level_i in 0..=15, then lay each level bit out as a plane packed
        // exactly like the codes (bit i of the vector is bit i % 64 of word
        // i / 64, little-endian bytes).
        let lo = rotated.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = rotated.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let max_level = ((1u32 << QUERY_BITS) - 1) as f32;
        let delta = if hi > lo { (hi - lo) / max_level } else { 0.0 };
        let bytes_per_vec = rotated.len() / 8;
        let mut planes = vec![0u8; QUERY_BITS * bytes_per_vec];
        if delta > 0.0 {
            for (i, &v) in rotated.iter().enumerate() {
                let level = ((v - lo) / delta).round().clamp(0.0, max_level) as u32;
                for (j, plane) in planes.chunks_exact_mut(bytes_per_vec).enumerate() {
                    if (level >> j) & 1 == 1 {
                        if let Some(byte) = plane.get_mut(i / 8) {
                            *byte |= 1u8 << (i % 8);
                        }
                    }
                }
            }
        }

        // E[<sign(Ro), Ro>] for a unit vector o under a random rotation is
        // sqrt(2 * padded_dim / pi); dividing by it makes the estimate an
        // inner product on the original scale.
        let d = rotated.len() as f32;
        let inv_scale = 1.0 / (2.0 * d / std::f32::consts::PI).sqrt();

        RaBitQQueryState {
            norm_sq,
            planes,
            bytes_per_vec,
            lo,
            delta,
            rotated_sum,
            inv_scale,
        }
    }
}

impl RaBitQCodebook {
    /// Serialize to bytes for snapshot persistence.
    pub fn to_bytes(&self) -> Vec<u8> {
        let header = serde_json::json!({
            "type": "rabitq",
            "dim": self.dim,
            "padded_dim": self.padded_dim,
        });
        let header_bytes = serde_json::to_vec(&header).unwrap();

        let signs_bytes: Vec<u8> = self
            .signs_pre
            .iter()
            .chain(self.signs_post.iter())
            .flat_map(|f| f.to_le_bytes())
            .collect();

        let mut buf = Vec::new();
        buf.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(&header_bytes);
        buf.extend_from_slice(&signs_bytes);
        buf
    }

    /// Deserialize from bytes.
    pub fn from_bytes(data: &[u8]) -> anyhow::Result<Self> {
        let mut pos = 0usize;
        let header_len = u32::from_le_bytes(
            super::take(data, &mut pos, 4, "RaBitQ header_len")?
                .try_into()
                .unwrap(),
        ) as usize;
        let header_bytes = super::take(data, &mut pos, header_len, "RaBitQ header")?;
        let header: serde_json::Value = serde_json::from_slice(header_bytes)?;

        let dim = header["dim"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("RaBitQ header missing dim"))?
            as usize;
        let padded_dim = header["padded_dim"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("RaBitQ header missing padded_dim"))?
            as usize;

        let float_data = &data[pos..];
        let all_signs: Vec<f32> = float_data
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();

        if all_signs.len() < padded_dim * 2 {
            anyhow::bail!("RaBitQ: truncated sign data");
        }

        let signs_pre = all_signs[..padded_dim].to_vec();
        let signs_post = all_signs[padded_dim..padded_dim * 2].to_vec();

        Ok(RaBitQCodebook {
            dim,
            padded_dim,
            signs_pre,
            signs_post,
        })
    }

    /// Memory usage of the codebook itself (bytes).
    pub fn memory_bytes(&self) -> usize {
        self.signs_pre.len() * 4 + self.signs_post.len() * 4
    }
}

/// Precomputed query state for fast distance computation.
pub struct RaBitQQueryState {
    pub norm_sq: f32,
    /// `QUERY_BITS` planes of `bytes_per_vec` bytes each, packed like the
    /// codes: plane j holds bit j of every rotated query component's level.
    planes: Vec<u8>,
    bytes_per_vec: usize,
    /// Level 0 and the level step of the rotated query's scalar quantization.
    lo: f32,
    delta: f32,
    /// Sum of every rotated query component.
    rotated_sum: f32,
    /// 1 / sqrt(2 * padded_dim / pi), see [`RaBitQCodebook::query_state`].
    inv_scale: f32,
}

/// Bits per rotated query component in the asymmetric estimate.
const QUERY_BITS: usize = 4;

impl RaBitQQueryState {
    /// Estimate inner product <q, x> for an encoded vector.
    /// Higher = more similar (for cosine/dot product metrics).
    ///
    /// the RaBitQ estimator, `<x, q> ~ ||x|| * <sign(Rx), Rq> /
    /// E[<sign(Ro), Ro>]` for unit `o`, with the query at `QUERY_BITS` bits.
    ///
    /// The estimator this replaced scored `(2 * matching_bits / d - 1) *
    /// ||Rq||_1 * |sum(Rx)| / d`. `sum(Rx)` is the sum of the rotated
    /// components, a random projection of x that is near zero for a large
    /// share of vectors and unrelated to the L1 norm the comment beside it
    /// claimed. It multiplied every candidate's score by an independent
    /// random factor, so the over-fetch window kept the wrong rows: at 100k x
    /// 64 cosine a stored row's own vector came back first for 152 of 200
    /// queries and recall@10 was 0.40 even after the exact rescore.
    pub fn estimate_ip(&self, codes: &RaBitQCodes, idx: usize) -> f32 {
        let norm_sq = codes.norms_sq.get(idx).copied().unwrap_or(0.0);
        norm_sq.sqrt() * self.estimate_unit_ip(codes, idx)
    }

    /// `<x / ||x||, q>`: the estimate with the row's norm divided out.
    fn estimate_unit_ip(&self, codes: &RaBitQCodes, idx: usize) -> f32 {
        let bytes_per_vec = codes.bytes_per_vec;
        let offset = idx * bytes_per_vec;
        self.signed_dot(&codes.bits[offset..offset + bytes_per_vec]) * self.inv_scale
    }

    /// `<sign(Rx), Rq>` for one code, `bits` of `rotated.len() / 8` bytes,
    /// with the query at `QUERY_BITS` bits.
    ///
    /// Run-time dispatch, as in `index/simd.rs`: the images
    /// build the shard for baseline x86-64, which has no POPCNT, so every
    /// popcount below is a bit-twiddling sequence. The same body is compiled
    /// again with avx2 and popcnt enabled and chosen when the CPU reports
    /// both. Integer arithmetic, so the results are identical (a 768-d search
    /// on the x86 proof runner read 72 ms as built, 43 ms with the dispatch).
    #[inline]
    pub fn signed_dot(&self, vec_bits: &[u8]) -> f32 {
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx2,popcnt")]
            unsafe fn avx2(q: &RaBitQQueryState, vec_bits: &[u8]) -> f32 {
                // Codes of whole 32-byte lanes (256 coded dimensions and up,
                // every 768-d embedding) take the vector kernel; narrower
                // ones keep the word loop.
                if vec_bits.len() >= 32
                    && vec_bits.len() % 32 == 0
                    && q.planes.len() == QUERY_BITS * vec_bits.len()
                {
                    let (set_bits, weighted) = popcounts_avx2(vec_bits, &q.planes);
                    return q.combine(set_bits, weighted);
                }
                q.signed_dot_generic(vec_bits)
            }
            if super::simd::avx2_kernels_active() && std::arch::is_x86_feature_detected!("popcnt") {
                // SAFETY: the CPU reports avx2 and popcnt.
                return unsafe { avx2(self, vec_bits) };
            }
        }
        self.signed_dot_generic(vec_bits)
    }

    #[inline(always)]
    fn signed_dot_generic(&self, vec_bits: &[u8]) -> f32 {
        // Sum over the code's set bits of Rq_i ~ lo * set_bits + delta *
        // sum_j 2^j * popcount(code & plane_j). Then <sign(Rx), Rq> =
        // 2 * set - sum(Rq). The popcounts run over 8-byte words (one POPCNT
        // each when the target has it), with a byte tail for codes under 8
        // bytes.
        let set_bits = popcount_and(vec_bits, vec_bits);
        let mut weighted = 0u32;
        for (j, plane) in self.planes.chunks_exact(self.bytes_per_vec).enumerate() {
            weighted += popcount_and(vec_bits, plane) << j;
        }
        self.combine(set_bits, weighted)
    }

    /// `2 * (lo * set_bits + delta * weighted) - sum(Rq)`, from the code's set
    /// bit count and the plane-weighted count of its overlaps with the query.
    #[inline(always)]
    fn combine(&self, set_bits: u32, weighted: u32) -> f32 {
        let set = self.lo * set_bits as f32 + self.delta * weighted as f32;
        2.0 * set - self.rotated_sum
    }

    /// Estimate the cosine of q and x. The cosine metric must rank by this,
    /// not by the inner product: rows of different norms rank differently,
    /// and a code-order score must sit on the same scale as an exact cosine
    /// from a raw partition when the two are merged.
    pub fn estimate_cosine(&self, codes: &RaBitQCodes, idx: usize) -> f32 {
        let q_norm = self.norm_sq.sqrt();
        if q_norm == 0.0 || codes.norms_sq.get(idx).is_none_or(|&n| n == 0.0) {
            return 0.0;
        }
        self.estimate_unit_ip(codes, idx) / q_norm
    }

    /// Estimate squared L2 distance ||q - x||².
    /// Lower = more similar.
    pub fn estimate_l2sq(&self, codes: &RaBitQCodes, idx: usize) -> f32 {
        let ip = self.estimate_ip(codes, idx);
        self.norm_sq + codes.norms_sq[idx] - 2.0 * ip
    }
}

impl RaBitQCodes {
    /// append another batch of codes (same codebook ⇒ same
    /// bytes_per_vec). Row order is preserved, so positional pairing with the
    /// partition's point_ids stays intact — the append path uses this instead
    /// of the raw-matrix zero-base rebuild that broke pairing.
    pub fn append(&mut self, other: RaBitQCodes) {
        assert_eq!(
            self.bytes_per_vec, other.bytes_per_vec,
            "RaBitQ append across different codebooks/padded dims"
        );
        self.bits.extend_from_slice(&other.bits);
        self.norms_sq.extend_from_slice(&other.norms_sq);
        self.rotated_sums.extend_from_slice(&other.rotated_sums);
        self.n += other.n;
    }

    /// keep only the rows named by `live` (ascending, each < n),
    /// returning a fresh `RaBitQCodes`. This is what lets the two dead-slot
    /// compactors stop excluding RaBitQ partitions.
    ///
    /// The layout makes this a copy, not surgery. `bits` is `n *
    /// bytes_per_vec` and `bytes_per_vec` is `padded_dim / 8` where
    /// `padded_dim = dim.next_power_of_two().max(8)` — a whole number of
    /// bytes, at least one, so no vector's code straddles a byte boundary
    /// with its neighbour's and a row is a plain slice. `norms_sq` and
    /// `rotated_sums` are parallel per-row f32 arrays.
    ///
    /// Row ORDER is preserved, so the positional pairing with the partition's
    /// `point_ids` survives as long as the caller selects the same `live`
    /// indices into both — the  hazard that `append` is written
    /// against. The caller must have already established that this partition's
    /// codes cover its points (`n == point_ids.len()`); selecting against a
    /// desynced partition would re-pair rows to the wrong ids, which is why
    /// both call sites check first and refuse otherwise.
    pub fn select_rows(&self, live: &[usize]) -> RaBitQCodes {
        let bpv = self.bytes_per_vec;
        let mut bits = Vec::with_capacity(live.len() * bpv);
        let mut norms_sq = Vec::with_capacity(live.len());
        let mut rotated_sums = Vec::with_capacity(live.len());
        for &i in live {
            debug_assert!(i < self.n, "select_rows index {i} past n={}", self.n);
            bits.extend_from_slice(&self.bits[i * bpv..(i + 1) * bpv]);
            norms_sq.push(self.norms_sq[i]);
            rotated_sums.push(self.rotated_sums[i]);
        }
        RaBitQCodes {
            bits,
            norms_sq,
            rotated_sums,
            n: live.len(),
            bytes_per_vec: bpv,
        }
    }

    /// True when the three parallel arrays agree with `n`. Both compactors
    /// gate on this: a `select_rows` over inconsistent arrays would panic on
    /// the slice or silently shorten a column.
    pub fn is_self_consistent(&self) -> bool {
        self.norms_sq.len() == self.n
            && self.rotated_sums.len() == self.n
            && self.bits.len() == self.n * self.bytes_per_vec
    }

    pub fn memory_bytes(&self) -> usize {
        self.bits.len() + self.norms_sq.len() * 4 + self.rotated_sums.len() * 4
    }

    /// Serialize codes for a partition snapshot.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16 + self.bits.len() + self.n * 8);
        buf.extend_from_slice(&(self.n as u32).to_le_bytes());
        buf.extend_from_slice(&(self.bytes_per_vec as u32).to_le_bytes());
        buf.extend_from_slice(&self.bits);
        for &v in &self.norms_sq {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.rotated_sums {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf
    }

    /// Deserialize codes from bytes.
    pub fn from_bytes(data: &[u8]) -> anyhow::Result<Self> {
        let mut pos = 0usize;
        let n = u32::from_le_bytes(
            super::take(data, &mut pos, 4, "RaBitQ codes n")?
                .try_into()
                .unwrap(),
        ) as usize;
        let bytes_per_vec = u32::from_le_bytes(
            super::take(data, &mut pos, 4, "RaBitQ codes bytes_per_vec")?
                .try_into()
                .unwrap(),
        ) as usize;

        let total_bits = n * bytes_per_vec;
        let bits_data = super::take(data, &mut pos, total_bits, "RaBitQ bits")?;
        let bits = bits_data.to_vec();

        let mut norms_sq = Vec::with_capacity(n);
        for _ in 0..n {
            let bytes = super::take(data, &mut pos, 4, "RaBitQ norm_sq")?;
            norms_sq.push(f32::from_le_bytes(bytes.try_into().unwrap()));
        }

        let mut rotated_sums = Vec::with_capacity(n);
        for _ in 0..n {
            let bytes = super::take(data, &mut pos, 4, "RaBitQ rotated_sum")?;
            rotated_sums.push(f32::from_le_bytes(bytes.try_into().unwrap()));
        }

        Ok(RaBitQCodes {
            bits,
            norms_sq,
            rotated_sums,
            n,
            bytes_per_vec,
        })
    }
}

/// In-place Fast Walsh-Hadamard Transform (unnormalized).
/// Input length must be a power of 2.
fn fwht_inplace(buf: &mut [f32]) {
    let n = buf.len();
    debug_assert!(n.is_power_of_two());

    let mut h = 1;
    while h < n {
        for i in (0..n).step_by(h * 2) {
            for j in i..i + h {
                let x = buf[j];
                let y = buf[j + h];
                buf[j] = x + y;
                buf[j + h] = x - y;
            }
        }
        h *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array2;

    #[test]
    fn test_fwht_roundtrip() {
        let mut buf = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        fwht_inplace(&mut buf);
        // After WHT, first basis vector → all 1s
        assert!(buf.iter().all(|&x| (x - 1.0).abs() < 1e-6));
        // Inverse: apply again and divide by n
        fwht_inplace(&mut buf);
        let n = buf.len() as f32;
        assert!((buf[0] / n - 1.0).abs() < 1e-6);
        assert!(buf[1..].iter().all(|&x| (x / n).abs() < 1e-6));
    }

    #[test]
    fn test_encode_and_search() {
        let dim = 128;
        let n = 100;
        let codebook = RaBitQCodebook::new(dim);

        // Generate random vectors
        let mut rng = ChaCha8Rng::seed_from_u64(42);
        let data: Vec<f32> = (0..n * dim).map(|_| rng.gen::<f32>() - 0.5).collect();
        let vectors = Array2::from_shape_vec((n, dim), data).unwrap();

        let codes = codebook.encode(&vectors);
        assert_eq!(codes.n, n);
        assert_eq!(codes.norms_sq.len(), n);

        // Query with first vector — should rank itself highly
        let query = vectors.row(0).to_vec();
        let state = codebook.query_state(&query);

        let mut scores: Vec<(usize, f32)> =
            (0..n).map(|i| (i, state.estimate_ip(&codes, i))).collect();
        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

        // Self-similarity should be in top-5
        let self_rank = scores.iter().position(|&(i, _)| i == 0).unwrap();
        assert!(self_rank < 5, "Self-rank {} too low", self_rank);
    }

    #[test]
    fn test_codebook_serialization() {
        let cb = RaBitQCodebook::new(256);
        let bytes = cb.to_bytes();
        let cb2 = RaBitQCodebook::from_bytes(&bytes).unwrap();
        assert_eq!(cb.dim, cb2.dim);
        assert_eq!(cb.padded_dim, cb2.padded_dim);
        assert_eq!(cb.signs_pre, cb2.signs_pre);
        assert_eq!(cb.signs_post, cb2.signs_post);
    }

    #[test]
    fn test_codes_serialization() {
        let dim = 64;
        let codebook = RaBitQCodebook::new(dim);
        let mut rng = ChaCha8Rng::seed_from_u64(99);
        let data: Vec<f32> = (0..10 * dim).map(|_| rng.gen::<f32>()).collect();
        let vectors = Array2::from_shape_vec((10, dim), data).unwrap();

        let codes = codebook.encode(&vectors);
        let bytes = codes.to_bytes();
        let codes2 = RaBitQCodes::from_bytes(&bytes).unwrap();

        assert_eq!(codes.n, codes2.n);
        assert_eq!(codes.bits, codes2.bits);
        assert_eq!(codes.norms_sq, codes2.norms_sq);
    }

    /// the estimate tracks the exact inner product. The pre-fix
    /// estimator scaled each row by |sum(Rx)|, an independent random factor,
    /// and read correlation 0.52 with self first for 19 of 50 queries here;
    /// the asymmetric estimator reads 0.80 and 50 of 50.
    #[test]
    fn gt315_estimate_tracks_the_exact_inner_product() {
        let (dim, n) = (64, 2_000);
        let codebook = RaBitQCodebook::new(dim);
        let mut rng = ChaCha8Rng::seed_from_u64(315);
        let mut data: Vec<f32> = (0..n * dim).map(|_| rng.gen::<f32>() - 0.5).collect();
        for row in data.chunks_mut(dim) {
            let norm = row.iter().map(|x| x * x).sum::<f32>().sqrt();
            row.iter_mut().for_each(|x| *x /= norm);
        }
        let vectors = Array2::from_shape_vec((n, dim), data).unwrap();
        let codes = codebook.encode(&vectors);

        let (mut self_first, mut sxy, mut sxx, mut syy, mut sx, mut sy, mut m) =
            (0, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
        for qi in (0..n).step_by(n / 50) {
            let q = vectors.row(qi).to_vec();
            let state = codebook.query_state(&q);
            let mut best = (usize::MAX, f32::MIN);
            for i in 0..n {
                let est = state.estimate_ip(&codes, i);
                if est > best.1 {
                    best = (i, est);
                }
                let exact: f32 = vectors.row(i).iter().zip(&q).map(|(a, b)| a * b).sum();
                let (x, y) = (exact as f64, est as f64);
                sx += x;
                sy += y;
                sxx += x * x;
                syy += y * y;
                sxy += x * y;
                m += 1.0;
            }
            if best.0 == qi {
                self_first += 1;
            }
        }
        let corr = (m * sxy - sx * sy) / ((m * sxx - sx * sx).sqrt() * (m * syy - sy * sy).sqrt());
        assert_eq!(self_first, 50, "self must score highest on the estimate");
        assert!(corr > 0.75, "estimate/exact correlation {corr:.3}");
    }

    /// The AVX2 `vpshufb` kernel returns the same counts as the word loop for
    /// every code width it takes (32-byte multiples), on random codes and
    /// planes including all-ones and all-zero rows. Skipped on a CPU without
    /// AVX2.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn popcounts_avx2_equals_the_word_loop() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            // Said out loud so a run log shows the comparison did not happen.
            eprintln!("popcounts_avx2: SKIPPED, this CPU does not report avx2");
            return;
        }
        let mut compared = 0u32;
        let mut x = 99u64;
        let mut next = || {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u8
        };
        for bpv in [32usize, 64, 96, 128, 512] {
            for trial in 0..40 {
                let mut code: Vec<u8> = (0..bpv).map(|_| next()).collect();
                let planes: Vec<u8> = (0..QUERY_BITS * bpv).map(|_| next()).collect();
                if trial == 0 {
                    code.iter_mut().for_each(|b| *b = 0xff);
                } else if trial == 1 {
                    code.iter_mut().for_each(|b| *b = 0);
                }
                let (set, weighted) = unsafe { popcounts_avx2(&code, &planes) };
                let want_set = popcount_and(&code, &code);
                let mut want_w = 0u32;
                for (j, plane) in planes.chunks_exact(bpv).enumerate() {
                    want_w += popcount_and(&code, plane) << j;
                }
                assert_eq!(
                    (set, weighted),
                    (want_set, want_w),
                    "bpv {bpv} trial {trial}"
                );
                compared += 1;
            }
        }
        eprintln!("popcounts_avx2: RAN, {compared} codes compared with the word loop");
    }

    /// `signed_dot` (the run-time dispatch, 8-byte word popcounts) must equal
    /// the byte-wise reference it replaced for every code width, including
    /// widths under 8 bytes and widths that are not a multiple of 8.
    #[test]
    fn signed_dot_matches_the_bytewise_reference() {
        fn reference(q: &RaBitQQueryState, v: &[u8]) -> f32 {
            let set_bits: u32 = v.iter().map(|b| b.count_ones()).sum();
            let mut weighted = 0u32;
            for (j, plane) in q.planes.chunks_exact(q.bytes_per_vec).enumerate() {
                let c: u32 = v.iter().zip(plane).map(|(a, b)| (a & b).count_ones()).sum();
                weighted += c << j;
            }
            2.0 * (q.lo * set_bits as f32 + q.delta * weighted as f32) - q.rotated_sum
        }
        for (dim, n) in [(3usize, 20usize), (8, 20), (64, 300), (100, 50), (768, 120)] {
            let codebook = RaBitQCodebook::new(dim);
            let mut rng = ChaCha8Rng::seed_from_u64(42 + dim as u64);
            let data: Vec<f32> = (0..n * dim).map(|_| rng.gen::<f32>() - 0.5).collect();
            let vectors = Array2::from_shape_vec((n, dim), data).unwrap();
            let codes = codebook.encode(&vectors);
            let state = codebook.query_state(&vectors.row(3).to_vec());
            let bpv = codes.bytes_per_vec;
            for i in 0..n {
                let v = &codes.bits[i * bpv..(i + 1) * bpv];
                assert_eq!(
                    state.signed_dot(v).to_bits(),
                    reference(&state, v).to_bits()
                );
                assert_eq!(
                    state.signed_dot_generic(v).to_bits(),
                    reference(&state, v).to_bits()
                );
            }
        }
    }

    /// Regression: dims < 8 must not panic on encode/query. next_power_of_two()
    /// alone yields padded_dim < 8 (e.g. dim=4 => 4), making bytes_per_vec == 0
    /// and indexing an empty bits vec. padded_dim is floored at 8.
    #[test]
    fn test_low_dim_does_not_panic() {
        for dim in [1usize, 2, 3, 4, 5, 7, 8] {
            let codebook = RaBitQCodebook::new(dim);
            assert!(codebook.padded_dim >= 8, "dim={dim} padded too small");

            let n = 10;
            let data: Vec<f32> = (0..n * dim).map(|i| (i % 7) as f32 - 3.0).collect();
            let vectors = Array2::from_shape_vec((n, dim), data).unwrap();
            let codes = codebook.encode(&vectors);
            assert_eq!(codes.n, n);
            assert!(codes.bytes_per_vec >= 1, "dim={dim} bytes_per_vec==0");

            // Query path must not panic either.
            let query = vectors.row(0).to_vec();
            let state = codebook.query_state(&query);
            let _ = state.estimate_ip(&codes, 0);
        }
    }
}
