//! Per-partition deltas (the 10-23 decision on compactor throughput, option
//! b): an LSM inside each partition, so a fold's cost follows its writes
//! rather than the partitions it touches.
//!
//! A fold that changes partition P (its base object plus up to K deltas)
//! writes one delta for P instead of rewriting it:
//!
//! - a delta cluster object (`MVS_RRC2`, built the usual way) holding the
//!   rows the fold adds to P, under a fresh partition id of its own, so its
//!   rows have stable `RowAddr`s and its sub-clusters rank by centroid in the
//!   head like any other;
//! - a sidecar (`MVS_RRX1`, below) with each added row's seq and the
//!   tombstones: the address and seq of every row of P (base or an older
//!   delta) the fold deletes or supersedes.
//!
//! The head lists the base and delta objects alike; `meta.json` says which
//! objects are P's deltas and names their sidecars (`FieldMeta::deltas`). A
//! reader's merged view of P is every row of the base and its deltas minus
//! the tombstoned addresses. Newest-wins is settled when the fold writes the
//! tombstone (it names the exact row its new version replaces), so the view
//! is a set difference, the rule the WAL-tail overlay applies. When P
//! reaches K deltas, or its delta rows pass a size, the next fold that
//! touches it rewrites the merged view as a new base and drops the deltas.
//!
//! ```text
//! MVS_RRX1 | u32 version | u32 base partition
//! u32 n, n x u64 seq                                  the delta object's rows, in row order
//! u32 m, m x (u32 pid, u16 sub, u32 row, u64 seq)     tombstones, sorted by address
//! u64 xxh3(everything before) | MVS_RRX1
//! ```

use anyhow::{ensure, Context, Result};
use xxhash_rust::xxh3::xxh3_64;

use super::cluster::RowAddr;

pub const RRX1_MAGIC: &[u8; 8] = b"MVS_RRX1";
pub const RRX1_VERSION: u32 = 1;

/// One delta's sidecar, decoded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sidecar {
    pub base_pid: u32,
    /// Seq of each row of the delta object, in sub-cluster then row order.
    pub seqs: Vec<u64>,
    /// Rows of the partition this delta deletes or supersedes, with the seq
    /// of the op that did.
    pub dead: Vec<(RowAddr, u64)>,
}

pub fn encode_sidecar(s: &Sidecar) -> Vec<u8> {
    let mut dead = s.dead.clone();
    dead.sort();
    dead.dedup_by_key(|d| d.0);
    let mut out = Vec::with_capacity(28 + s.seqs.len() * 8 + dead.len() * 18);
    out.extend_from_slice(RRX1_MAGIC);
    out.extend_from_slice(&RRX1_VERSION.to_le_bytes());
    out.extend_from_slice(&s.base_pid.to_le_bytes());
    out.extend_from_slice(&(s.seqs.len() as u32).to_le_bytes());
    for q in &s.seqs {
        out.extend_from_slice(&q.to_le_bytes());
    }
    out.extend_from_slice(&(dead.len() as u32).to_le_bytes());
    for (a, q) in &dead {
        out.extend_from_slice(&a.pid.to_le_bytes());
        out.extend_from_slice(&a.sub.to_le_bytes());
        out.extend_from_slice(&a.row.to_le_bytes());
        out.extend_from_slice(&q.to_le_bytes());
    }
    let d = xxh3_64(&out);
    out.extend_from_slice(&d.to_le_bytes());
    out.extend_from_slice(RRX1_MAGIC);
    out
}

pub fn decode_sidecar(b: &[u8]) -> Result<Sidecar> {
    ensure!(b.len() >= 36, "delta sidecar too short");
    ensure!(
        &b[..8] == RRX1_MAGIC && &b[b.len() - 8..] == RRX1_MAGIC,
        "not MVS_RRX1"
    );
    let d_at = b.len() - 16;
    ensure!(
        xxh3_64(&b[..d_at]) == u64::from_le_bytes(b[d_at..d_at + 8].try_into()?),
        "delta sidecar digest mismatch"
    );
    let body = &b[..d_at];
    let mut at = 8;
    let mut take = |n: usize| -> Result<&[u8]> {
        let s = body.get(at..at + n).context("truncated delta sidecar")?;
        at += n;
        Ok(s)
    };
    let version = u32::from_le_bytes(take(4)?.try_into()?);
    ensure!(version == RRX1_VERSION, "delta sidecar version {version}");
    let base_pid = u32::from_le_bytes(take(4)?.try_into()?);
    let n = u32::from_le_bytes(take(4)?.try_into()?) as usize;
    ensure!(n <= body.len() / 8, "sidecar declares {n} rows");
    let mut seqs = Vec::with_capacity(n);
    for _ in 0..n {
        seqs.push(u64::from_le_bytes(take(8)?.try_into()?));
    }
    let m = u32::from_le_bytes(take(4)?.try_into()?) as usize;
    ensure!(m <= body.len() / 18, "sidecar declares {m} tombstones");
    let mut dead = Vec::with_capacity(m);
    for _ in 0..m {
        let pid = u32::from_le_bytes(take(4)?.try_into()?);
        let sub = u16::from_le_bytes(take(2)?.try_into()?);
        let row = u32::from_le_bytes(take(4)?.try_into()?);
        let q = u64::from_le_bytes(take(8)?.try_into()?);
        dead.push((RowAddr { pid, sub, row }, q));
    }
    ensure!(at == body.len(), "trailing bytes in a delta sidecar");
    ensure!(
        dead.windows(2).all(|w| w[0].0 < w[1].0),
        "sidecar tombstones unsorted"
    );
    Ok(Sidecar {
        base_pid,
        seqs,
        dead,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sidecar_round_trips_and_refuses_a_flip() {
        let s = Sidecar {
            base_pid: 7,
            seqs: vec![3, 9, 12],
            dead: vec![
                (
                    RowAddr {
                        pid: 7,
                        sub: 1,
                        row: 4,
                    },
                    9,
                ),
                (
                    RowAddr {
                        pid: 2,
                        sub: 0,
                        row: 0,
                    },
                    3,
                ),
            ],
        };
        let b = encode_sidecar(&s);
        let back = decode_sidecar(&b).unwrap();
        assert_eq!(back.seqs, s.seqs);
        assert_eq!(back.dead.len(), 2);
        assert!(back.dead[0].0 < back.dead[1].0);
        let mut bad = b.clone();
        bad[20] ^= 1;
        assert!(decode_sidecar(&bad).is_err());
    }
}
