//! A multi-vector (late interaction) field of one generation, `MVS_MVF1`.
//!
//! One object per field per generation that changes it; a generation that
//! does not change the field carries the base's object by name. It holds
//! every live row's token vectors for the field, in two encodings:
//!
//! - `tok8`: per token an f32 amax, then `dim` int8, `x ~ q * amax / 127`,
//!   byte for byte the MVS shard's token segment rows ([`encode_rows`]).
//!   Search scores these ([`maxsim_rows8`]: cosine of the query token
//!   against the int8 row);
//! - `tok32`: per token `dim` f32, the exact floats, read by a fold that
//!   carries a row's vectors (a patch, or an upsert of other fields) and by
//!   a get-by-id.
//!
//! Layout, little-endian:
//!
//! ```text
//! magic(8) | u32 version | u32 0 | u64 docs                          header, 24 bytes
//! docs x (u16 id_len, id, u32 dim, u32 n_tokens,
//!         u64 off8, u64 off32, u64 xxh3 of the doc's tok32 bytes)    directory, by id
//! tok8 rows of every doc, in directory order                         tok8 section
//! tok32 rows of every doc, in directory order                        tok32 section
//! ```
//!
//! `off8` and `off32` are byte offsets inside their section. `meta.json`
//! names the three sections' ranges and digests ([`MultiRef`]), so a search
//! reads the directory and the tok8 section (two ranged GETs, both
//! digest-checked and cached by the block fetcher) and never the f32 copy.
//! The dimension is per document: the write path does not check a vector's
//! dimension against the field's, so a fold never refuses a row for it (a
//! refused fold would stop the namespace's compaction); a search whose query
//! dimension differs from a row's refuses, as the tail's search does.
//!
//! Cost (bounded on purpose, at the sizes the multi-vector namespaces have:
//! 22 documents and 737 tokens at most, 11-23): a fold that changes the
//! field rewrites the whole object, and a cold search reads the whole tok8
//! section. A field large enough for that to matter needs the 4.36
//! range-read layout (`rangeread/mv.rs`) as its search part, which is
//! approximate, so it is not this format.

use anyhow::{bail, ensure, Context, Result};
use xxhash_rust::xxh3::xxh3_64;


/// Bytes of one `tok8` row: an f32 amax, then `dim` int8.
pub fn row8_bytes(dim: usize) -> usize {
    4 + dim
}

/// Bytes of one `tok1` row (the sign bits; the range-read layout's, not this object's).
pub fn row1_bytes(dim: usize) -> usize {
    dim.div_ceil(8)
}

/// Bytes of one `tok32` row.
pub fn row32_bytes(dim: usize) -> usize {
    4 * dim
}

/// Append `tokens` (`n x dim`) as `tok8`, `tok1` and `tok32` rows. `q = round(x / amax * 127)` in f32, rounding half
/// away from zero, clamped to [-127, 127]; a token of all zeros has amax 0 and every `q` 0.
pub fn encode_rows(tokens: &[f32], dim: usize, tok8: &mut Vec<u8>, tok1: &mut Vec<u8>, tok32: &mut Vec<u8>) {
    for t in tokens.chunks_exact(dim) {
        let amax = t.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        tok8.extend_from_slice(&amax.to_le_bytes());
        let mut bits = vec![0u8; row1_bytes(dim)];
        for (j, &x) in t.iter().enumerate() {
            let q = if amax > 0.0 { (x / amax * 127.0).round().clamp(-127.0, 127.0) as i8 } else { 0 };
            tok8.push(q as u8);
            if q > 0 {
                bits[j / 8] |= 1 << (j % 8);
            }
            tok32.extend_from_slice(&x.to_le_bytes());
        }
        tok1.extend_from_slice(&bits);
    }
}

/// `tok8` rows back to f32 tokens, `x = q * amax / 127`.
pub fn dequantize_rows8(rows: &[u8], dim: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(rows.len() / row8_bytes(dim) * dim);
    for r in rows.chunks_exact(row8_bytes(dim)) {
        let amax = f32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        out.extend(r[4..].iter().map(|&b| (b as i8) as f32 * amax / 127.0));
    }
    out
}

/// MaxSim of a query (`n_q x dim`, flattened) against document tokens (`n_d x dim`): the sum over query tokens of
/// the best cosine against any document token. A cosine with a zero-norm side is 0.
pub fn maxsim_f32(query: &[f32], doc: &[f32], dim: usize) -> f32 {
    use crate::index::simd::{cosine_with_norm, l2_norm};
    let docs: Vec<&[f32]> = doc.chunks_exact(dim).collect();
    let doc_norms: Vec<f32> = docs.iter().map(|t| l2_norm(t)).collect();
    let mut total = 0.0f32;
    for q in query.chunks_exact(dim) {
        let qn = l2_norm(q);
        let mut best = f32::NEG_INFINITY;
        for (t, tn) in docs.iter().zip(&doc_norms) {
            let s = cosine_with_norm(q, t, qn, *tn);
            if s > best {
                best = s;
            }
        }
        if best > f32::NEG_INFINITY {
            total += best;
        }
    }
    total
}

/// MaxSim of a query against `tok8` rows, as the MVS shard scores a generation's rows: each row's int8 values stand
/// for the token (a cosine ignores the row's scale, so amax is not applied).
pub fn maxsim_rows8(query: &[f32], rows: &[u8], dim: usize) -> f32 {
    let doc: Vec<f32> = rows.chunks_exact(row8_bytes(dim)).flat_map(|r| r[4..].iter().map(|&b| (b as i8) as f32)).collect();
    maxsim_f32(query, &doc, dim)
}

pub const MVF1_MAGIC: &[u8; 8] = b"MVS_MVF1";
pub const MVF1_VERSION: u32 = 1;
const HEADER: usize = 24;

/// One document of the directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MvDoc {
    pub id: String,
    pub dim: u32,
    pub n_tokens: u32,
    /// Byte offset of its rows in the tok8 section.
    pub off8: u64,
    /// Byte offset of its rows in the tok32 section.
    pub off32: u64,
    /// xxh3-64 of its tok32 bytes.
    pub xxh3_32: u64,
}

impl MvDoc {
    pub fn len8(&self) -> u64 {
        self.n_tokens as u64 * row8_bytes(self.dim as usize) as u64
    }
    pub fn len32(&self) -> u64 {
        self.n_tokens as u64 * row32_bytes(self.dim as usize) as u64
    }
}

/// One document's rows, encoded, ready to be placed.
#[derive(Clone, Debug, PartialEq)]
pub struct DocRows {
    pub id: String,
    pub dim: u32,
    pub n_tokens: u32,
    pub tok8: Vec<u8>,
    pub tok32: Vec<u8>,
}

impl DocRows {
    /// A row's tokens (one `Vec` per token, every token the same length).
    pub fn encode(id: &str, tokens: &[Vec<f32>]) -> Result<Self> {
        ensure!(!tokens.is_empty(), "{id}: a multi-vector with no tokens");
        let dim = tokens[0].len();
        ensure!(dim > 0, "{id}: a multi-vector with 0-d tokens");
        ensure!(
            tokens.iter().all(|t| t.len() == dim),
            "{id}: a multi-vector's tokens differ in dimension"
        );
        let flat: Vec<f32> = tokens.iter().flatten().copied().collect();
        let (mut tok8, mut tok1, mut tok32) = (Vec::new(), Vec::new(), Vec::new());
        encode_rows(&flat, dim, &mut tok8, &mut tok1, &mut tok32);
        Ok(Self {
            id: id.to_string(),
            dim: u32::try_from(dim).context("token dimension")?,
            n_tokens: u32::try_from(tokens.len()).context("token count")?,
            tok8,
            tok32,
        })
    }

    /// The exact tokens back.
    pub fn tokens(&self) -> Vec<Vec<f32>> {
        decode_tokens32(&self.tok32, self.dim as usize)
    }
}

/// f32 rows as tokens.
pub fn decode_tokens32(rows: &[u8], dim: usize) -> Vec<Vec<f32>> {
    rows.chunks_exact(row32_bytes(dim))
        .map(|r| {
            r.chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        })
        .collect()
}

/// Where the sections of an encoded object are: `(offset, length, xxh3)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sections {
    pub dir: (u64, u64, u64),
    pub tok8: (u64, u64, u64),
    pub tok32: (u64, u64, u64),
    pub docs: u64,
    pub tokens: u64,
    /// f32 values held (`sum n_tokens * dim`), what GetStats counts.
    pub floats: u64,
}

/// Encode an object from documents sorted by id with no repeats.
pub fn encode(docs: &[DocRows]) -> Result<(Vec<u8>, Sections)> {
    ensure!(
        docs.windows(2).all(|w| w[0].id < w[1].id),
        "multi-vector documents must be sorted by id with no repeats"
    );
    let mut dir = Vec::new();
    let (mut off8, mut off32, mut tokens, mut floats) = (0u64, 0u64, 0u64, 0u64);
    for d in docs {
        ensure!(
            d.dim > 0 && d.n_tokens > 0,
            "{}: {} tokens of {} dimensions",
            d.id,
            d.n_tokens,
            d.dim
        );
        ensure!(
            d.tok8.len() as u64 == d.n_tokens as u64 * row8_bytes(d.dim as usize) as u64
                && d.tok32.len() as u64 == d.n_tokens as u64 * row32_bytes(d.dim as usize) as u64,
            "{}: rows do not match {} tokens of {} dimensions",
            d.id,
            d.n_tokens,
            d.dim
        );
        ensure!(
            d.id.len() <= u16::MAX as usize,
            "id of {} bytes",
            d.id.len()
        );
        dir.extend_from_slice(&(d.id.len() as u16).to_le_bytes());
        dir.extend_from_slice(d.id.as_bytes());
        dir.extend_from_slice(&d.dim.to_le_bytes());
        dir.extend_from_slice(&d.n_tokens.to_le_bytes());
        dir.extend_from_slice(&off8.to_le_bytes());
        dir.extend_from_slice(&off32.to_le_bytes());
        dir.extend_from_slice(&xxh3_64(&d.tok32).to_le_bytes());
        off8 += d.tok8.len() as u64;
        off32 += d.tok32.len() as u64;
        tokens += d.n_tokens as u64;
        floats += d.n_tokens as u64 * d.dim as u64;
    }
    for (what, n) in [
        ("directory", dir.len() as u64),
        ("tok8", off8),
        ("tok32", off32),
    ] {
        ensure!(
            n <= u32::MAX as u64,
            "a multi-vector field's {what} section of {n} bytes passes a block's 4 GiB"
        );
    }
    let mut out = Vec::with_capacity(HEADER + dir.len() + (off8 + off32) as usize);
    out.extend_from_slice(MVF1_MAGIC);
    out.extend_from_slice(&MVF1_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(docs.len() as u64).to_le_bytes());
    let d0 = out.len() as u64;
    out.extend_from_slice(&dir);
    let t8 = out.len() as u64;
    for d in docs {
        out.extend_from_slice(&d.tok8);
    }
    let t32 = out.len() as u64;
    for d in docs {
        out.extend_from_slice(&d.tok32);
    }
    let sec = |a: u64, b: u64| (a, b - a, xxh3_64(&out[a as usize..b as usize]));
    let sections = Sections {
        dir: sec(d0, t8),
        tok8: sec(t8, t32),
        tok32: sec(t32, out.len() as u64),
        docs: docs.len() as u64,
        tokens,
        floats,
    };
    Ok((out, sections))
}

/// The header's document count, checked.
pub fn decode_header(b: &[u8]) -> Result<u64> {
    ensure!(b.len() >= HEADER, "MVS_MVF1 header truncated");
    ensure!(&b[..8] == MVF1_MAGIC, "not an MVS_MVF1 object");
    let v = u32::from_le_bytes(b[8..12].try_into()?);
    ensure!(
        v == MVF1_VERSION,
        "MVS_MVF1 version {v}, this build reads {MVF1_VERSION}"
    );
    Ok(u64::from_le_bytes(b[16..24].try_into()?))
}

/// The directory section, checked: ids strictly increasing, rows packed in
/// order inside sections of `len8` and `len32` bytes.
pub fn decode_dir(b: &[u8], docs: u64, len8: u64, len32: u64) -> Result<Vec<MvDoc>> {
    let mut out = Vec::with_capacity(docs.min(1 << 20) as usize);
    let mut p = 0usize;
    let mut take = |n: usize| -> Result<&[u8]> {
        ensure!(b.len() >= p + n, "MVS_MVF1 directory truncated");
        let s = &b[p..p + n];
        p += n;
        Ok(s)
    };
    let (mut want8, mut want32) = (0u64, 0u64);
    for _ in 0..docs {
        let n = u16::from_le_bytes(take(2)?.try_into()?) as usize;
        let id = String::from_utf8(take(n)?.to_vec()).context("multi-vector document id")?;
        let dim = u32::from_le_bytes(take(4)?.try_into()?);
        let n_tokens = u32::from_le_bytes(take(4)?.try_into()?);
        let off8 = u64::from_le_bytes(take(8)?.try_into()?);
        let off32 = u64::from_le_bytes(take(8)?.try_into()?);
        let xxh3_32 = u64::from_le_bytes(take(8)?.try_into()?);
        let d = MvDoc {
            id,
            dim,
            n_tokens,
            off8,
            off32,
            xxh3_32,
        };
        ensure!(
            dim > 0 && n_tokens > 0 && off8 == want8 && off32 == want32,
            "MVS_MVF1 directory entry {} is not packed in order",
            d.id
        );
        if let Some(prev) = out.last() {
            let prev: &MvDoc = prev;
            ensure!(prev.id < d.id, "MVS_MVF1 directory not sorted at {}", d.id);
        }
        want8 += d.len8();
        want32 += d.len32();
        out.push(d);
    }
    ensure!(
        p == b.len(),
        "MVS_MVF1 directory has {} trailing bytes",
        b.len() - p
    );
    ensure!(
        want8 == len8 && want32 == len32,
        "MVS_MVF1 directory covers {want8} and {want32} bytes, the sections hold {len8} and {len32}"
    );
    Ok(out)
}

/// A whole object decoded: every document's rows, in id order. A fold
/// that rewrites the field copies the rows it keeps byte for byte.
pub fn decode(b: &[u8], sections: &Sections) -> Result<Vec<DocRows>> {
    let docs = decode_header(b)?;
    ensure!(
        docs == sections.docs,
        "MVS_MVF1 holds {docs} documents, meta names {}",
        sections.docs
    );
    let slice = |(off, len, xxh3): (u64, u64, u64), what: &str| -> Result<&[u8]> {
        let end = off.checked_add(len).context("section range")?;
        ensure!(
            end as usize <= b.len(),
            "MVS_MVF1 {what} section past the object"
        );
        let s = &b[off as usize..end as usize];
        ensure!(
            xxh3_64(s) == xxh3,
            "MVS_MVF1 {what} section does not match its xxh3"
        );
        Ok(s)
    };
    let dir = decode_dir(
        slice(sections.dir, "directory")?,
        docs,
        sections.tok8.1,
        sections.tok32.1,
    )?;
    let t8 = slice(sections.tok8, "tok8")?;
    let t32 = slice(sections.tok32, "tok32")?;
    dir.into_iter()
        .map(|d| {
            let r32 = &t32[d.off32 as usize..(d.off32 + d.len32()) as usize];
            if xxh3_64(r32) != d.xxh3_32 {
                bail!(
                    "MVS_MVF1 document {}: tok32 rows do not match their xxh3",
                    d.id
                );
            }
            Ok(DocRows {
                tok8: t8[d.off8 as usize..(d.off8 + d.len8()) as usize].to_vec(),
                tok32: r32.to_vec(),
                id: d.id,
                dim: d.dim,
                n_tokens: d.n_tokens,
            })
        })
        .collect()
}

/// A field as a search reads it: the directory and the tok8 section.
#[derive(Debug)]
pub struct MultiField {
    pub docs: Vec<MvDoc>,
    pub tok8: Vec<u8>,
}

impl MultiField {
    /// From the directory and tok8 section bytes `meta.json` names.
    pub fn decode(dir: &[u8], tok8: Vec<u8>, docs: u64, len32: u64) -> Result<Self> {
        let docs = decode_dir(dir, docs, tok8.len() as u64, len32)?;
        Ok(Self { docs, tok8 })
    }

    /// A document's tok8 rows.
    pub fn rows8(&self, d: &MvDoc) -> &[u8] {
        &self.tok8[d.off8 as usize..(d.off8 + d.len8()) as usize]
    }

    /// The directory entry of `id`.
    pub fn get(&self, id: &str) -> Option<&MvDoc> {
        self.docs
            .binary_search_by(|d| d.id.as_str().cmp(id))
            .ok()
            .map(|i| &self.docs[i])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;

    fn toks(n: usize, dim: usize, seed: f32) -> Vec<Vec<f32>> {
        (0..n)
            .map(|i| {
                (0..dim)
                    .map(|j| ((i * dim + j) as f32 * 0.37 + seed).sin())
                    .collect()
            })
            .collect()
    }

    fn object(docs: &[(&str, Vec<Vec<f32>>)]) -> (Vec<u8>, Sections, Vec<DocRows>) {
        let rows: Vec<DocRows> = docs
            .iter()
            .map(|(id, t)| DocRows::encode(id, t).unwrap())
            .collect();
        let (b, s) = encode(&rows).unwrap();
        (b, s, rows)
    }

    #[test]
    fn mvf1_round_trips_and_names_its_sections() {
        let (b, s, rows) = object(&[
            ("a", toks(3, 4, 0.1)),
            ("b", toks(5, 4, 0.7)),
            ("c", toks(1, 6, 1.3)),
        ]);
        assert_eq!((s.docs, s.tokens, s.floats), (3, 9, 3 * 4 + 5 * 4 + 6));
        assert_eq!(decode_header(&b).unwrap(), 3);
        let back = decode(&b, &s).unwrap();
        assert_eq!(back, rows);
        // f32 rows are the exact floats.
        assert_eq!(back[1].tokens(), toks(5, 4, 0.7));
        // The tok8 section is today's token segment encoding, row for row.
        let (mut t8, mut t1, mut t32) = (Vec::new(), Vec::new(), Vec::new());
        let flat: Vec<f32> = toks(3, 4, 0.1).into_iter().flatten().collect();
        encode_rows(&flat, 4, &mut t8, &mut t1, &mut t32);
        assert_eq!(&b[s.tok8.0 as usize..s.tok8.0 as usize + t8.len()], &t8[..]);
        let dir = decode_dir(
            &b[s.dir.0 as usize..(s.dir.0 + s.dir.1) as usize],
            3,
            s.tok8.1,
            s.tok32.1,
        )
        .unwrap();
        assert_eq!(
            dir[2].off8,
            rows[0].tok8.len() as u64 + rows[1].tok8.len() as u64
        );
        assert_eq!(dir[2].dim, 6);
    }

    #[test]
    fn mvf1_refuses_what_it_cannot_hold_exactly() {
        // Unsorted, repeated, empty and ragged input.
        let a = DocRows::encode("a", &toks(1, 2, 0.0)).unwrap();
        let b = DocRows::encode("b", &toks(1, 2, 0.0)).unwrap();
        assert!(encode(&[b.clone(), a.clone()]).is_err());
        assert!(encode(&[a.clone(), a.clone()]).is_err());
        assert!(DocRows::encode("e", &[]).is_err());
        assert!(DocRows::encode("r", &[vec![1.0, 2.0], vec![1.0]]).is_err());
        // A flipped byte in any section, or a directory that does not cover
        // its sections, is refused.
        let (bytes, s, _) = object(&[("a", toks(2, 3, 0.2)), ("b", toks(2, 3, 0.9))]);
        for at in [s.dir.0 + 3, s.tok8.0 + 1, s.tok32.0 + 5] {
            let mut bad = bytes.clone();
            bad[at as usize] ^= 0x40;
            assert!(decode(&bad, &s).is_err(), "flip at {at}");
        }
        let dir = &bytes[s.dir.0 as usize..(s.dir.0 + s.dir.1) as usize];
        assert!(decode_dir(dir, 2, s.tok8.1 + 1, s.tok32.1).is_err());
        assert!(decode_dir(dir, 3, s.tok8.1, s.tok32.1).is_err());
    }

    #[test]
    fn rows8_scores_match_dequantized_cosines() {
        let dim = 8;
        let doc: Vec<f32> = toks(4, dim, 0.4).into_iter().flatten().collect();
        let q: Vec<f32> = toks(3, dim, 2.2).into_iter().flatten().collect();
        let (mut t8, mut t1, mut t32) = (Vec::new(), Vec::new(), Vec::new());
        encode_rows(&doc, dim, &mut t8, &mut t1, &mut t32);
        let exact = maxsim_f32(&q, &doc, dim);
        let deq = maxsim_f32(&q, &dequantize_rows8(&t8, dim), dim);
        let r8 = maxsim_rows8(&q, &t8, dim);
        assert!((exact - r8).abs() < 0.02, "{exact} {r8}");
        assert!((deq - r8).abs() < 1e-5, "{deq} {r8}");
        // A query equal to the document scores one per query token.
        assert!((maxsim_f32(&doc, &doc, dim) - 4.0).abs() < 1e-5);
    }
}
