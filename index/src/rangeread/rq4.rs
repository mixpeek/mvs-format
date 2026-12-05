//! `rq4` code sections: 4-bit codes of each row's residual to its sub-cluster centroid, in the rotated space of
//! `rabitq1pr` ([`super::packed::PackedRotation`]), with a per-row uniform scale.
//!
//! A row `x` in a sub-cluster whose head centroid decodes to `c'` (int8, [`super::format::centroid_i8`]) is stored
//! as `y = R(x - c')` quantized to levels `L_i = round((y_i - lo) / delta)` in 0..=15, `lo = min y`,
//! `delta = (max y - lo) / 15` (0 when the row equals the centroid). `R` is orthonormal, so for a query `q`:
//!
//! ```text
//! <q, x> = <q, c'> + <Rq, y>  ~  <q, c'> + lo * sum(Rq) + delta * sum_i L_i (Rq)_i
//! ```
//!
//! Layout, `n` rows of a `dim`-wide field (`dim` a multiple of 64):
//!
//! ```text
//! u32 n | n x f32 lo | n x f32 delta | n x f32 ||x||^2 | n x dim/2 bytes of levels (component 2k low nibble)
//! ```
//!
//! Four bits a component estimate a cosine to about 1e-2, close enough that a rerank pool of a few times k keeps
//! the exact answer; the 1-bit `rabitq1` codes need a pool of 64 to 128 for the same recall.

use anyhow::{ensure, Result};

use super::format::Cursor;
use super::packed::PackedRotation;

/// One sub-cluster's `rq4` rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Rq4Section {
    pub n: usize,
    pub lo: Vec<f32>,
    pub delta: Vec<f32>,
    pub norms_sq: Vec<f32>,
    /// `n x dim/2` bytes.
    pub levels: Vec<u8>,
}

/// Bytes of one row's levels.
pub fn level_bytes(dim: usize) -> usize {
    dim / 2
}

/// Encode `rows` (`n x dim`, row-major) against `centroid`, the int8-decoded centroid the head stores.
pub fn encode(rot: &PackedRotation, rows: &[f32], centroid: &[f32]) -> Rq4Section {
    let dim = rot.dim();
    let n = rows.len() / dim;
    let mut s = Rq4Section {
        n,
        lo: Vec::with_capacity(n),
        delta: Vec::with_capacity(n),
        norms_sq: Vec::with_capacity(n),
        levels: Vec::with_capacity(n * level_bytes(dim)),
    };
    let mut r = vec![0f32; dim];
    for x in rows.chunks_exact(dim) {
        for i in 0..dim {
            r[i] = x[i] - centroid[i];
        }
        let y = rot.apply(&r);
        let lo = y.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = y.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let delta = if hi > lo { (hi - lo) / 15.0 } else { 0.0 };
        let level = |v: f32| -> u8 {
            if delta > 0.0 {
                ((v - lo) / delta).round().clamp(0.0, 15.0) as u8
            } else {
                0
            }
        };
        for pair in y.chunks_exact(2) {
            s.levels.push(level(pair[0]) | (level(pair[1]) << 4));
        }
        s.lo.push(lo);
        s.delta.push(delta);
        s.norms_sq.push(x.iter().map(|v| v * v).sum());
    }
    s
}

impl Rq4Section {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.n * 12 + self.levels.len());
        out.extend_from_slice(&(self.n as u32).to_le_bytes());
        for v in self.lo.iter().chain(&self.delta).chain(&self.norms_sq) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.levels);
        out
    }

    pub fn decode(bytes: &[u8], dim: usize) -> Result<Self> {
        let mut c = Cursor::new(bytes);
        let n = c.u32()? as usize;
        let lb = level_bytes(dim);
        ensure!(
            n.saturating_mul(12 + lb) + 4 == bytes.len(),
            "rq4 section declares {n} rows of {dim} dimensions in {} bytes",
            bytes.len()
        );
        let mut f = |k: usize| -> Result<Vec<f32>> { (0..k).map(|_| c.f32()).collect() };
        let lo = f(n)?;
        let delta = f(n)?;
        let norms_sq = f(n)?;
        let levels = c.take(n * lb)?.to_vec();
        Ok(Self { n, lo, delta, norms_sq, levels })
    }

    /// The rows `idx`, in that order, as a section of their own.
    pub fn select(&self, idx: &[usize]) -> Self {
        let lb = self.levels.len() / self.n.max(1);
        let mut s = Self { n: idx.len(), lo: vec![], delta: vec![], norms_sq: vec![], levels: vec![] };
        for &i in idx {
            s.lo.push(self.lo[i]);
            s.delta.push(self.delta[i]);
            s.norms_sq.push(self.norms_sq[i]);
            s.levels.extend_from_slice(&self.levels[i * lb..(i + 1) * lb]);
        }
        s
    }

    /// Append another section's rows.
    pub fn extend(&mut self, o: &Self) {
        self.n += o.n;
        self.lo.extend_from_slice(&o.lo);
        self.delta.extend_from_slice(&o.delta);
        self.norms_sq.extend_from_slice(&o.norms_sq);
        self.levels.extend_from_slice(&o.levels);
    }

    /// `<q, x_i> - <q, c'>`: `rq` is the rotated query, `rq_sum` the sum of its components.
    pub fn estimate_residual_ip(&self, rq: &[f32], rq_sum: f32, i: usize) -> f32 {
        let lb = rq.len() / 2;
        let row = &self.levels[i * lb..(i + 1) * lb];
        let mut acc = 0f32;
        for (k, &b) in row.iter().enumerate() {
            acc += rq[2 * k] * (b & 0x0f) as f32 + rq[2 * k + 1] * (b >> 4) as f32;
        }
        self.lo[i] * rq_sum + self.delta[i] * acc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_track_the_exact_inner_product() {
        let dim = 128;
        let rot = PackedRotation::new(dim).unwrap();
        let mut s = 7u64;
        let mut rnd = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 33) as f32 / (1u64 << 31) as f32) - 0.5
        };
        let rows: Vec<f32> = (0..dim * 50).map(|_| rnd()).collect();
        let centroid = crate::rangeread::format::centroid_i8(&(0..dim).map(|_| rnd() * 0.1).collect::<Vec<_>>());
        let sec = Rq4Section::decode(&encode(&rot, &rows, &centroid).encode(), dim).unwrap();
        let q: Vec<f32> = (0..dim).map(|_| rnd()).collect();
        let rq = rot.apply(&q);
        let rq_sum: f32 = rq.iter().sum();
        let qc: f32 = q.iter().zip(&centroid).map(|(a, b)| a * b).sum();
        for i in 0..50 {
            let x = &rows[i * dim..(i + 1) * dim];
            let exact: f32 = q.iter().zip(x).map(|(a, b)| a * b).sum();
            let est = qc + sec.estimate_residual_ip(&rq, rq_sum, i);
            assert!((est - exact).abs() < 0.3, "row {i}: {est} against {exact}");
            assert!((sec.norms_sq[i] - x.iter().map(|v| v * v).sum::<f32>()).abs() < 1e-4);
        }
    }
}
