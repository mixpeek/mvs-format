//! MUVERA fixed dimensional encodings (spec B.10.7): one dense vector per multi-vector, so a dense index finds a
//! multi-vector field's candidates and MaxSim ranks them.
//!
//! Every random choice is one bit of xxh3-64 with the field's seed, so this module and `python/mvs/muvera.py` give
//! the same floats bit for bit; `conformance/muvera/vectors.json` pins them (`tests/muvera_vectors.rs`).

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_64_with_seed;

const SIMHASH: u8 = 1;
const PROJECT: u8 = 2;

/// One field's encoding, as `meta.json`'s `candidates` record names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Params {
    pub dim: u32,
    /// SimHash bits a repetition splits tokens by: `2^k_sim` clusters.
    pub k_sim: u32,
    /// Coordinates a token is projected to; 0 keeps all `dim`.
    pub d_proj: u32,
    pub reps: u32,
    pub seed: u64,
    /// A document's empty cluster takes the projection of its token nearest in SimHash bits.
    pub fill_empty: bool,
}

impl Params {
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.dim > 0 && self.k_sim <= 8 && self.reps > 0 && self.d_proj <= self.dim,
            "muvera params out of range: {self:?}"
        );
        Ok(())
    }

    pub fn block(&self) -> usize {
        if self.d_proj == 0 {
            self.dim as usize
        } else {
            self.d_proj as usize
        }
    }

    pub fn out_dim(&self) -> usize {
        self.reps as usize * (1usize << self.k_sim) * self.block()
    }
}

/// +1.0 when the low bit of `xxh3_64(tag | rep | a | b, seed)` (u8 then three u32 little-endian) is 0, else -1.0.
pub fn sign(tag: u8, rep: u32, a: u32, b: u32, seed: u64) -> f64 {
    let mut k = [0u8; 13];
    k[0] = tag;
    k[1..5].copy_from_slice(&rep.to_le_bytes());
    k[5..9].copy_from_slice(&a.to_le_bytes());
    k[9..13].copy_from_slice(&b.to_le_bytes());
    if xxh3_64_with_seed(&k, seed) & 1 == 0 {
        1.0
    } else {
        -1.0
    }
}

/// The signs of every repetition: `(simhash k_sim x dim, projection d_proj x dim)`, row-major.
pub struct Tables {
    p: Params,
    reps: Vec<(Vec<f64>, Vec<f64>)>,
}

impl Tables {
    pub fn new(p: &Params) -> Result<Self> {
        p.check()?;
        let dim = p.dim as usize;
        let table = |tag: u8, r: u32, rows: u32| -> Vec<f64> {
            let mut v = Vec::with_capacity(rows as usize * dim);
            for a in 0..rows {
                for b in 0..p.dim {
                    v.push(sign(tag, r, a, b, p.seed));
                }
            }
            v
        };
        let reps = (0..p.reps).map(|r| (table(SIMHASH, r, p.k_sim), table(PROJECT, r, p.d_proj))).collect();
        Ok(Self { p: p.clone(), reps })
    }

    /// The encoding of one multi-vector (`n x dim`, flattened): repetition, then cluster, then coordinate. A query
    /// sums its tokens' projections per cluster; a document averages them.
    pub fn fde(&self, tokens: &[f32], query: bool) -> Result<Vec<f32>> {
        let p = &self.p;
        let dim = p.dim as usize;
        ensure!(!tokens.is_empty() && tokens.len() % dim == 0, "{} floats are not tokens of {dim}", tokens.len());
        let n = tokens.len() / dim;
        let (nb, blk) = (1usize << p.k_sim, p.block());
        let mut out = vec![0f32; p.out_dim()];
        // Each dot is summed left to right over the coordinates in f64.
        let dot = |row: &[f64], t: &[f32]| -> f64 {
            let mut s = 0f64;
            for (g, x) in row.iter().zip(t) {
                s += g * *x as f64;
            }
            s
        };
        for (r, (g, s)) in self.reps.iter().enumerate() {
            let mut cl = Vec::with_capacity(n);
            let mut proj = Vec::with_capacity(n * blk);
            for t in tokens.chunks_exact(dim) {
                let mut c = 0usize;
                for j in 0..p.k_sim as usize {
                    if dot(&g[j * dim..(j + 1) * dim], t) > 0.0 {
                        c |= 1 << j;
                    }
                }
                cl.push(c);
                if p.d_proj == 0 {
                    proj.extend_from_slice(t);
                } else {
                    for q in 0..blk {
                        proj.push(dot(&s[q * dim..(q + 1) * dim], t) as f32);
                    }
                }
            }
            let base = r * nb * blk;
            let mut count = vec![0u32; nb];
            for (i, &c) in cl.iter().enumerate() {
                let o = &mut out[base + c * blk..base + (c + 1) * blk];
                for (a, b) in o.iter_mut().zip(&proj[i * blk..(i + 1) * blk]) {
                    *a += *b;
                }
                count[c] += 1;
            }
            if query {
                continue;
            }
            for c in 0..nb {
                let o = &mut out[base + c * blk..base + (c + 1) * blk];
                if count[c] > 0 {
                    let k = count[c] as f32;
                    o.iter_mut().for_each(|a| *a /= k);
                } else if p.fill_empty {
                    // The token whose bits are nearest; ties go to the earliest token.
                    let i = (0..n).min_by_key(|&i| ((cl[i] ^ c).count_ones(), i)).unwrap_or(0);
                    o.copy_from_slice(&proj[i * blk..(i + 1) * blk]);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_document_encodings_track_maxsim() {
        let p = Params { dim: 16, k_sim: 3, d_proj: 8, reps: 10, seed: 42, fill_empty: true };
        let t = Tables::new(&p).unwrap();
        let tok = |seed: f32, n: usize| -> Vec<f32> { (0..n * 16).map(|i| (i as f32 * 0.71 + seed).sin()).collect() };
        let d = tok(0.3, 6);
        let fd = t.fde(&d, false).unwrap();
        assert_eq!(fd.len(), p.out_dim());
        let near: f32 = t.fde(&d[..32], true).unwrap().iter().zip(&fd).map(|(a, b)| a * b).sum();
        let far: f32 = t.fde(&tok(9.1, 2), true).unwrap().iter().zip(&fd).map(|(a, b)| a * b).sum();
        assert!(near > far, "{near} {far}");
    }
}
