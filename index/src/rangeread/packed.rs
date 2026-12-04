//! Packed residual codes for the dense range-read layout (`codes=rabitq1pr`,
//! step (b) of .
//!
//! `rabitq1` pads the rotation to the next power of two, so a 768-d code is
//! 1,024 bits. Here the rotation has the vector's own dimension, so the code
//! is `dim` bits (96 bytes at 768), and it encodes the residual `x - c` to the
//! row's cluster centroid `c` as the head stores it (int8). The estimate is
//! the RaBitQ paper's:
//!
//! `<q, x> ~ <q, c> + scale * <sign(R(x - c)), Rq>`, with
//! `scale = ||x - c||^2 / ||R(x - c)||_1` (the per-vector correction folded
//! into one f32), and the query rotated and held at 4 bits as `rabitq1` does.
//!
//! A row is the code, `scale` and `||x||^2` (for cosine and L2): 104 bytes at
//! 768 against 132 for `rabitq1`.
//!
//! The rotation is structured, so nothing is stored and writer and reader
//! rebuild it bit for bit from a fixed seed on any platform: three rounds of
//! random signs, a Walsh-Hadamard transform over each power-of-two block of
//! the dimension (768 = 3 x 256), and a random permutation. Each step is
//! orthogonal, so the whole is; after two rounds every output mixes every
//! input. It uses only adds and multiplies (no transcendental functions), so
//! there is no libm difference between machines.

use anyhow::{ensure, Result};

/// Rotation rounds (see the module note).
const ROUNDS: usize = 3;
/// The rotation's seed. Changing it changes every `rabitq1pr` code: it is part
/// of the format.
const SEED: u64 = 0x6d76_735f_7272_7062; // "mvs_rrpb"

/// Whether `dim` can carry packed codes: a whole number of 64-bit words.
pub fn usable(dim: usize) -> bool {
    dim > 0 && dim.is_multiple_of(64)
}

/// The largest power of two dividing `dim`.
fn block_of(dim: usize) -> usize {
    1 << dim.trailing_zeros()
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The dimension-exact rotation for `dim`.
#[derive(Clone, Debug)]
pub struct PackedRotation {
    dim: usize,
    block: usize,
    scale: f32,
    signs: Vec<Vec<f32>>,
    perms: Vec<Vec<u32>>,
}

impl PackedRotation {
    pub fn new(dim: usize) -> Result<Self> {
        ensure!(
            usable(dim),
            "packed codes need a dimension that is a multiple of 64, not {dim}"
        );
        let block = block_of(dim);
        let mut st = SEED ^ (dim as u64).wrapping_mul(0x2545_f491_4f6c_dd1d);
        let mut signs = Vec::with_capacity(ROUNDS);
        let mut perms = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            signs.push(
                (0..dim)
                    .map(|_| {
                        if splitmix(&mut st) & 1 == 0 {
                            1.0
                        } else {
                            -1.0
                        }
                    })
                    .collect(),
            );
            let mut p: Vec<u32> = (0..dim as u32).collect();
            for i in (1..dim).rev() {
                let j = (splitmix(&mut st) % (i as u64 + 1)) as usize;
                p.swap(i, j);
            }
            perms.push(p);
        }
        Ok(Self {
            dim,
            block,
            scale: 1.0 / (block as f32).sqrt(),
            signs,
            perms,
        })
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Code bytes a row.
    pub fn code_bytes(&self) -> usize {
        self.dim / 8
    }

    /// `R v`.
    pub fn apply(&self, v: &[f32]) -> Vec<f32> {
        debug_assert_eq!(v.len(), self.dim);
        let mut x = v.to_vec();
        let mut y = vec![0.0f32; self.dim];
        for r in 0..ROUNDS {
            for (a, s) in x.iter_mut().zip(&self.signs[r]) {
                *a *= s;
            }
            for blk in x.chunks_exact_mut(self.block) {
                let mut h = 1;
                while h < blk.len() {
                    for i in (0..blk.len()).step_by(h * 2) {
                        for j in i..i + h {
                            let (a, b) = (blk[j], blk[j + h]);
                            blk[j] = a + b;
                            blk[j + h] = a - b;
                        }
                    }
                    h *= 2;
                }
                for a in blk.iter_mut() {
                    *a *= self.scale;
                }
            }
            for (i, &p) in self.perms[r].iter().enumerate() {
                y[p as usize] = x[i];
            }
            std::mem::swap(&mut x, &mut y);
        }
        x
    }

    /// Encode `rows` (`n x dim`) against `centroid`: sign bits of
    /// `R(x - c)` (bit `i` of byte `i / 8` set where component `i` is at least
    /// 0, the packing `rabitq1` uses), each row's `scale` and `||x||^2`.
    pub fn encode(&self, rows: &[f32], centroid: &[f32]) -> PackedSection {
        let d = self.dim;
        let n = rows.len() / d;
        let bpv = self.code_bytes();
        let mut bits = vec![0u8; n * bpv];
        let mut scale = Vec::with_capacity(n);
        let mut norms_sq = Vec::with_capacity(n);
        let mut r = vec![0.0f32; d];
        for i in 0..n {
            let x = &rows[i * d..(i + 1) * d];
            for ((o, &a), &c) in r.iter_mut().zip(x).zip(centroid) {
                *o = a - c;
            }
            let rr = self.apply(&r);
            let code = &mut bits[i * bpv..(i + 1) * bpv];
            let mut l1 = 0.0f32;
            for (k, &v) in rr.iter().enumerate() {
                if v >= 0.0 {
                    code[k / 8] |= 1 << (k % 8);
                }
                l1 += v.abs();
            }
            let r2: f32 = r.iter().map(|v| v * v).sum();
            scale.push(if l1 > 0.0 { r2 / l1 } else { 0.0 });
            norms_sq.push(x.iter().map(|v| v * v).sum());
        }
        PackedSection {
            n,
            bits,
            scale,
            norms_sq,
        }
    }

    /// The query's state for [`PackedSection::estimate_ip`].
    pub fn query_state(&self, query: &[f32]) -> crate::index::rabitq::RaBitQQueryState {
        let norm_sq: f32 = query.iter().map(|&x| x * x).sum();
        crate::index::rabitq::RaBitQQueryState::from_rotated(norm_sq, &self.apply(query))
    }
}

/// One cluster's packed residual codes.
#[derive(Clone, Debug, PartialEq)]
pub struct PackedSection {
    pub n: usize,
    pub bits: Vec<u8>,
    pub scale: Vec<f32>,
    pub norms_sq: Vec<f32>,
}

impl PackedSection {
    /// `n`, `n x bpv` code bytes, `n` scales, `n` squared norms.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.bits.len() + self.n * 8);
        out.extend_from_slice(&(self.n as u32).to_le_bytes());
        out.extend_from_slice(&self.bits);
        for &x in self.scale.iter().chain(&self.norms_sq) {
            out.extend_from_slice(&x.to_le_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8], bpv: usize) -> Result<Self> {
        let mut c = super::format::Cursor::new(bytes);
        let n = c.u32()? as usize;
        ensure!(
            n.saturating_mul(bpv + 8) + 4 == bytes.len(),
            "packed code section declares {n} rows in {} bytes",
            bytes.len()
        );
        let bits = c.take(n * bpv)?.to_vec();
        let mut scale = Vec::with_capacity(n);
        for _ in 0..n {
            scale.push(c.f32()?);
        }
        let mut norms_sq = Vec::with_capacity(n);
        for _ in 0..n {
            norms_sq.push(c.f32()?);
        }
        Ok(Self {
            n,
            bits,
            scale,
            norms_sq,
        })
    }

    /// `<q, x_i>`: `q_dot_c` is the query's dot with the cluster centroid the
    /// codes were encoded against.
    pub fn estimate_ip(
        &self,
        state: &crate::index::rabitq::RaBitQQueryState,
        q_dot_c: f32,
        i: usize,
    ) -> f32 {
        let bpv = self.bits.len() / self.n.max(1);
        q_dot_c + self.scale[i] * state.signed_dot(&self.bits[i * bpv..(i + 1) * bpv])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: usize, d: usize, seed: u64) -> Vec<f32> {
        let mut st = seed;
        (0..n * d)
            .map(|_| ((splitmix(&mut st) >> 40) as f32 / (1u64 << 24) as f32) - 0.5)
            .collect()
    }

    #[test]
    fn the_rotation_is_orthogonal_and_dimension_exact() {
        let r = PackedRotation::new(768).unwrap();
        assert_eq!(r.code_bytes(), 96);
        let v = rows(2, 768, 1);
        let (a, b) = (&v[..768], &v[768..]);
        let (ra, rb) = (r.apply(a), r.apply(b));
        let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f32>();
        assert!((dot(&ra, &ra) - dot(a, a)).abs() < 1e-3 * dot(a, a));
        assert!((dot(&ra, &rb) - dot(a, b)).abs() < 1e-3 * dot(a, a).sqrt() * dot(b, b).sqrt());
        // Every output depends on every input after the rounds.
        let mut e = vec![0.0f32; 768];
        e[5] = 1.0;
        assert!(r.apply(&e).iter().all(|x| x.abs() > 0.0));
    }

    #[test]
    fn the_rotation_is_the_same_on_every_build() {
        // A golden value: the codes on disk depend on these bits.
        let r = PackedRotation::new(64).unwrap();
        let mut e = vec![0.0f32; 64];
        e[0] = 1.0;
        let out = r.apply(&e);
        let h = out
            .iter()
            .fold(0u64, |h, x| h.rotate_left(5) ^ x.to_bits() as u64);
        let again = PackedRotation::new(64).unwrap().apply(&e);
        assert_eq!(out, again);
        assert_eq!(h, GOLDEN_64, "the rabitq1pr rotation changed: {h:#x}");
    }

    const GOLDEN_64: u64 = 0xfe63_b87c_8343_d685;

    #[test]
    fn dimensions_off_a_word_are_refused() {
        assert!(PackedRotation::new(100).is_err());
        assert!(usable(384) && usable(1536) && !usable(100));
    }

    #[test]
    fn on_clustered_rows_the_residual_estimate_beats_the_padded_one() {
        // Rows near their centroid, as a k-means cluster's are: the residual
        // codes spend their bits on the spread around the centroid, so the
        // estimate's error is a fraction of the padded codes' on the same rows.
        let d = 768;
        let r = PackedRotation::new(d).unwrap();
        let noise = rows(400, d, 2);
        let base = rows(1, d, 4);
        let x: Vec<f32> = (0..400 * d).map(|i| base[i % d] + 0.3 * noise[i]).collect();
        let mut c = vec![0.0f32; d];
        for i in 0..400 {
            for k in 0..d {
                c[k] += x[i * d + k] / 400.0;
            }
        }
        let c = crate::rangeread::format::centroid_i8(&c);
        let sec = r.encode(&x, &c);
        let back = PackedSection::decode(&sec.encode(), r.code_bytes()).unwrap();
        assert_eq!(back, sec);
        assert!(PackedSection::decode(&sec.encode()[..100], r.code_bytes()).is_err());

        let padded = crate::index::rabitq::RaBitQCodebook::new(d);
        let block = ndarray::Array2::from_shape_vec((400, d), x.clone()).unwrap();
        let pcodes = padded.encode(&block);
        let (mut e_packed, mut e_padded) = (0.0f64, 0.0f64);
        for qi in 0..20 {
            let q = rows(1, d, 100 + qi);
            let st = r.query_state(&q);
            let pst = padded.query_state(&q);
            let qc: f32 = q.iter().zip(&c).map(|(a, b)| a * b).sum();
            for i in 0..400 {
                let exact: f32 = q
                    .iter()
                    .zip(&x[i * d..(i + 1) * d])
                    .map(|(a, b)| a * b)
                    .sum();
                e_packed += ((sec.estimate_ip(&st, qc, i) - exact) as f64).powi(2);
                e_padded += ((pst.estimate_ip(&pcodes, i) - exact) as f64).powi(2);
            }
        }
        assert!(
            e_packed < 0.25 * e_padded,
            "packed residual error {e_packed} against padded {e_padded}"
        );
    }
}
