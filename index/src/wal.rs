//! WAL commit objects (spec A.3.3), for appends and for a reader's tail: the rows written after the current
//! generation's frontier. Upserts of dense vectors and deletes are encoded; a reader refuses any other op kind it
//! meets in the tail rather than answer without it.

use std::io::Cursor;

use anyhow::{bail, ensure, Context, Result};
use rmpv::Value;
use xxhash_rust::xxh3::xxh3_64;

use crate::store::Store;
use crate::v2::keys;
use crate::v2::types::{NamespaceId, Position};

const MAGIC: &[u8; 8] = b"MVS2WAL1";
const HEADER: usize = 64;
const FOOTER: usize = 16;
const CRC_FLAG: u32 = 0x8000_0000;
const ZSTD: u16 = 1;
const RAW_LIMIT: usize = 65_536;

/// One op of a commit, as this crate writes and reads them.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// The id, its dense vectors by field, and its payload JSON object.
    Upsert { id: String, vectors: Vec<(String, Vec<f32>)>, payload: serde_json::Map<String, serde_json::Value> },
    Delete { id: String },
}

fn f32_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn encode_op(op: &Op) -> Result<Vec<u8>> {
    let (kind, body) = match op {
        Op::Upsert { id, vectors, payload } => {
            let vecs = vectors
                .iter()
                .map(|(n, v)| {
                    Value::Array(vec![
                        Value::from(n.as_str()),
                        Value::Map(vec![(Value::from("Dense"), Value::Binary(f32_bytes(v)))]),
                    ])
                })
                .collect();
            // Compact JSON with sorted keys, as the shard's serde_json and the Python writer write it.
            let json = serde_json::to_vec(&serde_json::Value::Object(payload.clone()))?;
            (1u8, Value::Array(vec![Value::from(id.as_str()), Value::Array(vecs), Value::Binary(json)]))
        }
        Op::Delete { id } => (3u8, Value::Array(vec![Value::from(id.as_str())])),
    };
    let mut frame = vec![kind];
    rmpv::encode::write_value(&mut frame, &body)?;
    Ok(frame)
}

/// The bytes of commit `n` holding `ops`.
pub fn encode_commit(n: u64, ops: &[Op], writer: [u8; 16], nonce: u64, created_ms: u64) -> Result<Vec<u8>> {
    ensure!(n >= 1, "commit numbers start at 1");
    let mut frames = Vec::new();
    for op in ops {
        let frame = encode_op(op)?;
        frames.extend_from_slice(&((frame.len() as u32) | CRC_FLAG).to_le_bytes());
        frames.extend_from_slice(&crc32fast::hash(&frame).to_le_bytes());
        frames.extend_from_slice(&frame);
    }
    let (stored, flags) =
        if frames.len() > RAW_LIMIT { (zstd::bulk::compress(&frames, 1)?, ZSTD) } else { (frames, 0) };
    let mut out = Vec::with_capacity(HEADER + stored.len() + FOOTER);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&writer);
    out.extend_from_slice(&nonce.to_le_bytes());
    out.extend_from_slice(&created_ms.to_le_bytes());
    out.extend_from_slice(&(ops.len() as u32).to_le_bytes());
    out.extend_from_slice(&(stored.len() as u64).to_le_bytes());
    debug_assert_eq!(out.len(), HEADER);
    out.extend_from_slice(&stored);
    let d = xxh3_64(&out);
    out.extend_from_slice(&d.to_le_bytes());
    out.extend_from_slice(MAGIC);
    Ok(out)
}

fn str_of(v: &Value) -> Result<String> {
    v.as_str().map(str::to_string).context("expected a string")
}

fn decode_op(frame: &[u8]) -> Result<Op> {
    let kind = frame[0];
    let v = rmpv::decode::read_value(&mut Cursor::new(&frame[1..]))?;
    let a = v.as_array().context("op payload is not an array")?;
    match kind {
        1 => {
            ensure!(a.len() == 3, "upsert of {} members", a.len());
            let mut vectors = Vec::new();
            for e in a[1].as_array().context("vectors")? {
                let e = e.as_array().context("vector entry")?;
                let name = str_of(&e[0])?;
                let m = e[1].as_map().context("vector value")?;
                let (tag, bytes) = m.first().context("empty vector value")?;
                if tag.as_str() != Some("Dense") {
                    bail!("UnknownTag: vector kind {tag} in the tail is not read by this searcher");
                }
                let b = match bytes {
                    Value::Binary(b) => b,
                    _ => bail!("dense vector is not bytes"),
                };
                ensure!(b.len() % 4 == 0, "f32 bytes not a multiple of 4");
                vectors.push((name, b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()));
            }
            let json = match &a[2] {
                Value::Binary(b) => b.clone(),
                Value::String(s) => s.as_bytes().to_vec(),
                _ => bail!("upsert payload is not bytes"),
            };
            let payload = match serde_json::from_slice(&json)? {
                serde_json::Value::Object(m) => m,
                _ => bail!("upsert payload is not a JSON object"),
            };
            Ok(Op::Upsert { id: str_of(&a[0])?, vectors, payload })
        }
        3 => Ok(Op::Delete { id: str_of(&a[0])? }),
        2 | 4 | 5 => bail!("op kind {kind} in the tail is not read by this searcher"),
        _ => bail!("UnknownTag: op kind {kind}"),
    }
}

/// Every check of A.3.3.1; the commit number and its ops.
pub fn decode_commit(data: &[u8]) -> Result<(u64, Vec<Op>)> {
    ensure!(data.len() >= HEADER + FOOTER, "commit object of {} bytes", data.len());
    ensure!(&data[..8] == MAGIC && &data[data.len() - 8..] == MAGIC, "bad commit magic");
    let u16_at = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(data[o..o + 8].try_into().unwrap());
    ensure!(u16_at(8) == 1, "UnknownTag: commit object version {}", u16_at(8));
    let flags = u16_at(10);
    let n = u64_at(12);
    let count = u32_at(52) as usize;
    let blen = u64_at(56) as usize;
    let end = data.len() - FOOTER;
    ensure!(xxh3_64(&data[..end]) == u64_at(end), "commit {n} digest mismatch");
    ensure!(HEADER + blen == end, "commit {n} body length disagrees with the object");
    let stored = &data[HEADER..end];
    let body = if flags & ZSTD != 0 { zstd::stream::decode_all(stored)? } else { stored.to_vec() };
    let mut ops = Vec::with_capacity(count);
    let mut at = 0;
    for i in 0..count {
        ensure!(at + 8 <= body.len(), "commit {n}: frame {i} header truncated");
        let raw = u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
        let crc = u32::from_le_bytes(body[at + 4..at + 8].try_into().unwrap());
        ensure!(raw & CRC_FLAG != 0, "commit {n}: frame {i} has no CRC");
        let len = (raw & !CRC_FLAG) as usize;
        at += 8;
        ensure!(len > 0 && at + len <= body.len(), "commit {n}: frame {i} truncated");
        let frame = &body[at..at + len];
        ensure!(crc32fast::hash(frame) == crc, "commit {n}: frame {i} CRC mismatch");
        ops.push(decode_op(frame)?);
        at += len;
    }
    ensure!(at == body.len(), "commit {n}: trailing bytes after {count} frames");
    Ok((n, ops))
}

/// Commit numbers present under the namespace's `wal/`, newest first (one LIST).
pub fn commits(store: &Store, ns: &NamespaceId) -> Result<Vec<(u64, String)>> {
    let prefix = keys::wal_prefix(ns);
    let mut out: Vec<(u64, String)> = store
        .list(&prefix)?
        .into_iter()
        .filter_map(|k| {
            let name = k.rsplit('/').next()?.to_string();
            keys::parse_wal_commit(&name).map(|p| (p.0, k))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(out)
}

/// Append `ops` as the next commit of `ns`, create-only. The commit number.
pub fn append(store: &Store, ns: &str, ops: &[Op]) -> Result<u64> {
    let nsid = NamespaceId::new(ns.to_string()).map_err(|e| anyhow::anyhow!("{e}"))?;
    // One wave lists the chain and the WAL. The newest commit present is the head; the chain entry is read only
    // when the WAL holds none (a generation built without a WAL, or one that folded every commit and had them
    // collected), since a collector removes the oldest commits first and never the newest.
    let lists = store.list_many(&[keys::chain_prefix(&nsid), keys::wal_prefix(&nsid)])?;
    let newest = lists[1].iter().filter_map(|k| keys::parse_wal_commit(k).map(|p| p.0)).max();
    let head = match (newest, lists[0].first()) {
        (Some(c), _) => c,
        (None, Some(k)) => crate::v2::segment::ChainEntry::decode(&store.get(k)?)?.frontier.0,
        (None, None) => 0,
    };
    let n = head + 1;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let mut writer = [0u8; 16];
    writer[..8].copy_from_slice(&(now.as_nanos() as u64).to_le_bytes());
    writer[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    let bytes = encode_commit(n, ops, writer, now.as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15, now.as_millis() as u64)?;
    store.put_if_absent(&keys::wal_commit(&nsid, Position(n)), bytes)?;
    Ok(n)
}
