//! `mvs v2-fsck`: invariant I19 of an MVS v2 namespace prefix (design
//! Mixpeek's object-storage design (internal) 9.1, A1),
//! from the stored bytes, without the shard.
//!
//! A SECOND READER, like the rest of this crate: the commit frame, the chain
//! entry and the setsum are parsed here from the design and the frame header
//! comment (`shard-rs/src/v2/write/frame.rs`), not by sharing the writer's
//! code. `shard-rs/tests/v2_setsum_msf_read.rs` pins the two together.
//!
//! What it checks, per namespace `ns/<namespace>/`:
//!
//! - every chain entry records `wal_setsum` (64 hex) and `wal_ops`;
//! - each entry's sum equals its predecessor's plus the digests of every op of
//!   the WAL commits between their frontiers, while those commits are retained.
//!   A digest is `sha256(op-kind byte || payload)` over the op's stored frame;
//!   the sum is 8 little-endian `u32` lanes of it, lane `i` added modulo the
//!   `i`-th of the eight largest primes below 2^32;
//! - every commit object decodes with the checks of spec A.3.3.1 steps 1 to
//!   10, including a closed op-kind vocabulary (1 to 5) and a header commit
//!   number equal to the one its key names;
//! - the WAL has no hole above its oldest retained commit.
//!
//! A step whose commits the janitor already deleted is `could_not_measure`,
//! never a pass. Chain order comes from each entry's own `seq` and every
//! commit's number from its header, so the check does not depend on how keys
//! are spelled, beyond each WAL key having to name its own header's number.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fsck::Verdict;
use crate::prefix::Dataset;

const PRIMES: [u32; 8] = [
    4_294_967_291,
    4_294_967_279,
    4_294_967_231,
    4_294_967_197,
    4_294_967_189,
    4_294_967_161,
    4_294_967_143,
    4_294_967_111,
];

/// A running setsum and its op count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub lanes: [u32; 8],
    pub ops: u64,
}

impl Sum {
    pub fn insert_frame(&mut self, kind: u8, payload: &[u8]) {
        let mut h = Sha256::new();
        h.update([kind]);
        h.update(payload);
        let d = h.finalize();
        for i in 0..8 {
            let v = u32::from_le_bytes([d[4 * i], d[4 * i + 1], d[4 * i + 2], d[4 * i + 3]])
                % PRIMES[i];
            self.lanes[i] = ((self.lanes[i] as u64 + v as u64) % PRIMES[i] as u64) as u32;
        }
        self.ops += 1;
    }

    pub fn add(self, o: Sum) -> Sum {
        let mut lanes = [0u32; 8];
        for i in 0..8 {
            lanes[i] = ((self.lanes[i] as u64 + o.lanes[i] as u64) % PRIMES[i] as u64) as u32;
        }
        Sum {
            lanes,
            ops: self.ops + o.ops,
        }
    }

    pub fn hex(&self) -> String {
        self.lanes
            .iter()
            .flat_map(|l| l.to_le_bytes())
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn parse(hex: &str, ops: u64) -> Option<Sum> {
        if hex.len() != 64 {
            return None;
        }
        let mut lanes = [0u32; 8];
        for (i, lane) in lanes.iter_mut().enumerate() {
            let mut b = [0u8; 4];
            for (j, byte) in b.iter_mut().enumerate() {
                let at = (4 * i + j) * 2;
                *byte = u8::from_str_radix(hex.get(at..at + 2)?, 16).ok()?;
            }
            *lane = u32::from_le_bytes(b);
            if *lane >= PRIMES[i] {
                return None;
            }
        }
        Some(Sum { lanes, ops })
    }
}

const MAGIC: &[u8; 8] = b"MVS2WAL1";
const HEADER: usize = 64;
const FOOTER: usize = 16;
const CRC_FLAG: u32 = 1 << 31;

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

/// The commit number a WAL key names: `wal/<desc(n)>.wal`, where `desc(n)` is
/// `u64::MAX - n` as exactly 20 decimal digits (spec A.2.4).
pub fn key_commit(key: &str) -> Option<u64> {
    let stem = key.rsplit('/').next()?.strip_suffix(".wal")?;
    if stem.len() != 20 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse::<u64>().ok().map(|d| u64::MAX - d)
}

/// One v2 commit object: its number and the setsum of its ops.
pub fn commit_sum(bytes: &[u8]) -> Result<(u64, Sum)> {
    if bytes.len() < HEADER + FOOTER {
        bail!("commit object of {} bytes", bytes.len());
    }
    if &bytes[..8] != MAGIC || &bytes[bytes.len() - 8..] != MAGIC {
        bail!("bad commit magic");
    }
    let version = u16::from_le_bytes([bytes[8], bytes[9]]);
    if version != 1 {
        bail!("commit object version {version}");
    }
    let end = bytes.len() - FOOTER;
    if xxhash_rust::xxh3::xxh3_64(&bytes[..end]) != u64_at(bytes, end) {
        bail!("commit object digest mismatch");
    }
    if HEADER as u64 + u64_at(bytes, 56) != end as u64 {
        bail!("commit body length disagrees with the object");
    }
    let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
    let commit = u64_at(bytes, 12);
    let count = u32_at(bytes, 52) as usize;
    let stored = &bytes[HEADER..end];
    let owned;
    let body: &[u8] = if flags & 1 != 0 {
        owned = zstd::stream::decode_all(stored).context("zstd body")?;
        &owned
    } else {
        stored
    };
    let mut sum = Sum::default();
    let mut at = 0usize;
    for i in 0..count {
        if at + 8 > body.len() {
            bail!("commit {commit}: frame {i} header truncated");
        }
        let raw = u32_at(body, at);
        if raw & CRC_FLAG == 0 {
            bail!("commit {commit}: frame {i} has no CRC");
        }
        let len = (raw & !CRC_FLAG) as usize;
        let crc = u32_at(body, at + 4);
        at += 8;
        if len == 0 || at + len > body.len() {
            bail!("commit {commit}: frame {i} truncated");
        }
        let frame = &body[at..at + len];
        if crc32fast::hash(frame) != crc {
            bail!("commit {commit}: frame {i} CRC mismatch");
        }
        if !(1..=5).contains(&frame[0]) {
            bail!("commit {commit}: frame {i} has op kind {}, outside 1 to 5", frame[0]);
        }
        sum.insert_frame(frame[0], &frame[1..]);
        at += len;
    }
    if at != body.len() {
        bail!("commit {commit}: trailing bytes after {count} frames");
    }
    Ok((commit, sum))
}

#[derive(Deserialize)]
struct Entry {
    seq: u64,
    gen_id: String,
    frontier: u64,
    #[serde(default)]
    wal_setsum: String,
    #[serde(default)]
    wal_ops: u64,
}

#[derive(Debug, Serialize)]
pub struct Step {
    pub seq: u64,
    pub gen_id: String,
    pub frontier: u64,
    pub verdict: Verdict,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub namespace: String,
    pub chain_entries: usize,
    pub wal_commits: usize,
    pub steps: Vec<Step>,
    /// Problems outside a chain step (WAL holes, unreadable objects).
    pub findings: Vec<String>,
    /// The WAL's running setsum at its newest commit (64 hex, ops), when the
    /// chain records sums and the tail is retained.
    pub wal_running: Option<(u64, String, u64)>,
}

impl Report {
    pub fn failed(&self) -> usize {
        self.findings.len()
            + self
                .steps
                .iter()
                .filter(|s| s.verdict == Verdict::Fail)
                .count()
    }
    pub fn unmeasured(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.verdict == Verdict::CouldNotMeasure)
            .count()
    }
}

async fn objects(ds: &Dataset, dir: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    for name in ds.list(&ds.store_key(dir)).await? {
        let key = ds.store_key(&format!("{dir}{name}"));
        out.push((key.clone(), ds.get(&key).await?));
    }
    Ok(out)
}

/// I19 over namespace `ns` of a v2 store.
pub async fn check(ds: &Dataset, ns: &str) -> Result<Report> {
    let root = format!("ns/{ns}/");
    let mut findings = Vec::new();
    let mut entries: Vec<Entry> = Vec::new();
    for (key, bytes) in objects(ds, &format!("{root}chain/")).await? {
        match serde_json::from_slice::<Entry>(&bytes) {
            Ok(e) => entries.push(e),
            Err(e) => findings.push(format!("{key}: not a chain entry: {e}")),
        }
    }
    entries.sort_by_key(|e| e.seq);
    let mut wal: BTreeMap<u64, Sum> = BTreeMap::new();
    for (key, bytes) in objects(ds, &format!("{root}wal/")).await? {
        match commit_sum(&bytes) {
            Ok((n, _)) if key_commit(&key) != Some(n) => findings.push(match key_commit(&key) {
                Some(k) => format!("{key}: header says commit {n}, the key names commit {k}"),
                None => format!("{key}: header says commit {n}; the key is not wal/<desc(n)>.wal"),
            }),
            Ok((n, s)) => {
                if wal.insert(n, s).is_some() {
                    findings.push(format!("{key}: a second object claims commit {n}"));
                }
            }
            Err(e) => findings.push(format!("{key}: {e:#}")),
        }
    }
    if let (Some(&lo), Some(&hi)) = (wal.keys().next(), wal.keys().next_back()) {
        let holes: Vec<u64> = (lo..=hi).filter(|n| !wal.contains_key(n)).take(8).collect();
        if !holes.is_empty() {
            findings.push(format!(
                "WAL holes above its oldest retained commit {lo}: {holes:?}"
            ));
        }
    }
    let range = |lo: u64, hi: u64| -> Option<Sum> {
        (lo + 1..=hi).try_fold(Sum::default(), |acc, n| wal.get(&n).map(|s| acc.add(*s)))
    };

    let mut steps = Vec::new();
    let (mut prev_f, mut prev) = (0u64, Some(Sum::default()));
    for (i, e) in entries.iter().enumerate() {
        if e.seq != i as u64 + 1 {
            findings.push(format!("chain entry seq {} where {} belongs", e.seq, i + 1));
        }
        let rec = Sum::parse(&e.wal_setsum, e.wal_ops);
        let (verdict, detail) = match (prev, rec) {
            (_, None) => (
                Verdict::Fail,
                format!("records no usable wal_setsum ({:?})", e.wal_setsum),
            ),
            (None, Some(_)) => (
                Verdict::CouldNotMeasure,
                "its base records no usable sum".to_string(),
            ),
            (Some(p), Some(r)) => match range(prev_f, e.frontier) {
                Some(t) if p.add(t) == r => (
                    Verdict::Pass,
                    format!("{} ops through commit {}", r.ops, e.frontier),
                ),
                Some(t) => (
                    Verdict::Fail,
                    format!(
                        "records {} over {} ops; its base plus commits ({prev_f}, {}] is {} over {} ops",
                        r.hex(),
                        r.ops,
                        e.frontier,
                        p.add(t).hex(),
                        p.add(t).ops
                    ),
                ),
                None if r.ops < p.ops => (
                    Verdict::Fail,
                    format!("covers {} ops, fewer than its base's {}", r.ops, p.ops),
                ),
                None => (
                    Verdict::CouldNotMeasure,
                    format!("commits ({prev_f}, {}] are no longer retained", e.frontier),
                ),
            },
        };
        steps.push(Step {
            seq: e.seq,
            gen_id: e.gen_id.clone(),
            frontier: e.frontier,
            verdict,
            detail,
        });
        prev_f = e.frontier;
        prev = rec;
    }
    let head = wal.keys().next_back().copied().unwrap_or(0).max(prev_f);
    let wal_running = prev
        .and_then(|p| range(prev_f, head).map(|t| p.add(t)))
        .map(|s| (head, s.hex(), s.ops));
    Ok(Report {
        namespace: ns.to_string(),
        chain_entries: entries.len(),
        wal_commits: wal.len(),
        steps,
        findings,
        wal_running,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A commit object built from the spec's layout (A.3.3.1), uncompressed.
    fn object(commit: u64, kinds: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        for &k in kinds {
            let frame = [k, 0xc0];
            body.extend_from_slice(&(frame.len() as u32 | CRC_FLAG).to_le_bytes());
            body.extend_from_slice(&crc32fast::hash(&frame).to_le_bytes());
            body.extend_from_slice(&frame);
        }
        let mut b = vec![0u8; HEADER];
        b[..8].copy_from_slice(MAGIC);
        b[8..10].copy_from_slice(&1u16.to_le_bytes());
        b[12..20].copy_from_slice(&commit.to_le_bytes());
        b[52..56].copy_from_slice(&(kinds.len() as u32).to_le_bytes());
        b[56..64].copy_from_slice(&(body.len() as u64).to_le_bytes());
        b.extend_from_slice(&body);
        let d = xxhash_rust::xxh3::xxh3_64(&b);
        b.extend_from_slice(&d.to_le_bytes());
        b.extend_from_slice(MAGIC);
        b
    }

    #[test]
    fn every_op_kind_in_the_vocabulary_decodes() {
        let (n, s) = commit_sum(&object(3, &[1, 2, 3, 4, 5])).unwrap();
        assert_eq!((n, s.ops), (3, 5));
    }

    #[test]
    fn an_op_kind_outside_one_to_five_is_refused() {
        for k in [0u8, 6, 9] {
            let e = commit_sum(&object(1, &[1, k])).unwrap_err().to_string();
            assert!(e.contains("op kind"), "{e}");
        }
    }

    #[test]
    fn a_key_names_its_commit_in_descending_form() {
        assert_eq!(key_commit("ns/a/wal/18446744073709551614.wal"), Some(1));
        assert_eq!(key_commit("ns/a/wal/18446744073709551615.wal"), Some(0));
        assert_eq!(key_commit("ns/a/wal/00000000000000000001.wal"), Some(u64::MAX - 1));
        assert_eq!(key_commit("ns/a/wal/1.wal"), None);
        assert_eq!(key_commit("ns/a/wal/18446744073709551614.tmp"), None);
        assert_eq!(key_commit("ns/a/wal/1844674407370955161x.wal"), None);
    }

    #[tokio::test]
    async fn a_commit_under_another_commits_key_is_a_finding() {
        let dir = tempfile::tempdir().unwrap();
        let wal = dir.path().join("ns/bad/wal");
        std::fs::create_dir_all(&wal).unwrap();
        std::fs::write(dir.path().join("ns/bad/exists.json"), b"{}").unwrap();
        std::fs::write(wal.join("18446744073709551614.wal"), object(2, &[1])).unwrap();
        let ds = Dataset::local(dir.path().to_str().unwrap(), "bad", "s0").unwrap();
        let r = check(&ds, "bad").await.unwrap();
        assert_eq!(r.wal_commits, 0);
        assert!(r.findings.iter().any(|f| f.contains("header says commit 2")), "{:?}", r.findings);
    }
}
