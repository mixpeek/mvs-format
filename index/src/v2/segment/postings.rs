//! Postings for one payload field under one vector field.
//!
//! - Keyword equality: the `MVS_RRD1` directory of the range-read layout (values and row
//!   totals, `rangeread::format`) and `MVS_RRK1` row sets: per value its rows
//!   only, as sorted `u64` ordinals `(head cluster << 32) | row`, the address
//!   space of `MVS_RRN1`. No SQ4 codes are copied (the 10-23 decision: at
//!   3,072-d a copied code is about 1.5 KB a row a value). Each directory
//!   entry's region names its value's row set: `region_off` and `region_len`
//!   are the section's place in the `MVS_RRK1` object, `list_len` its length
//!   and `list_xxh3` its digest, so the directory alone addresses every set.
//!
//! ```text
//! MVS_RRK1 | u32 version | u32 0
//! per value, in directory order: u64 n, n x u64 ordinal (sorted, distinct)
//! footer: u32 values, per value (u64 off, u64 n, u64 xxh3 of the section)
//! u32 footer_len | u64 xxh3(everything before) | MVS_RRK1
//! ```
//! - Numeric and date ranges, new: `MVS_RRN1`, a column of `(f64 value, u32
//!   cluster, u32 row)` sorted by value in 16 KiB pages, then a footer with
//!   each page's first and last value and digest and each cluster's min and
//!   max (design 7.5 puts those in the head's tag table; they sit in this
//!   footer instead, read in the same GET as the page table, so the head stays
//!   one size whatever the namespace filters on). Clusters are head ordinals.
//!
//! ```text
//! MVS_RRN1 | u32 version | u32 0
//! page*: u32 n, n x (f64 value, u32 cluster, u32 row)
//! footer: u32 pages, per page (f64 first, f64 last, u64 off, u32 len, u32 n, u64 xxh3),
//!         u32 clusters, per cluster (f64 min, f64 max), u64 entries
//! u32 footer_len | u64 xxh3(everything before) | MVS_RRN1
//! ```

//! - `MVS_RRS1`, a column of a path's scalar
//!   strings sorted by bytes, `(string, cluster, row)` in 16 KiB pages, with
//!   each page's first and last string in the footer. A lexicographic range
//!   (the shard's datetime comparison) or a prefix reads the pages that can
//!   hold it, and every string predicate is tested on the strings themselves.
//!
//! ```text
//! MVS_RRS1 | u32 version | u32 0
//! page*: u32 n, n x (u16 len, len bytes, u32 cluster, u32 row)
//! footer: u32 pages, per page (u16 len, first, u16 len, last, u64 off, u32 len, u32 n, u64 xxh3),
//!         u64 entries
//! u32 footer_len | u64 xxh3(everything before) | MVS_RRS1
//! ```
//!
//! The row 42 parts sit in `GenerationMeta.postings` beside the payload
//! paths, under names no payload path can take (a path never starts with a
//! '.'): [`ROWS_PART`], and [`aux_name`] of a path per [`Aux`].

use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use xxhash_rust::xxh3::xxh3_64;

use crate::rangeread::format::{encode_attr_dir, AttrValue};

pub const RRN1_MAGIC: &[u8; 8] = b"MVS_RRN1";
pub const RRN1_VERSION: u32 = 1;
const ENTRY: usize = 16;
const PAGE_ENTRIES: usize = (super::runs::PAGE_TARGET - 4) / ENTRY;

/// A filter condition one postings object answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Eq(String),
    In(Vec<String>),
    /// `lo <= v <= hi` with each side inclusive or not; `None` is unbounded.
    Range {
        lo: Option<(f64, bool)>,
        hi: Option<(f64, bool)>,
    },
}

impl Condition {
    pub fn admits(&self, v: f64) -> bool {
        match self {
            Condition::Range { lo, hi } => {
                lo.is_none_or(|(l, inc)| if inc { v >= l } else { v > l })
                    && hi.is_none_or(|(h, inc)| if inc { v <= h } else { v < h })
            }
            _ => false,
        }
    }

    fn overlaps(&self, min: f64, max: f64) -> bool {
        match self {
            Condition::Range { lo, hi } => {
                lo.is_none_or(|(l, inc)| if inc { max >= l } else { max > l })
                    && hi.is_none_or(|(h, inc)| if inc { min <= h } else { min < h })
            }
            _ => false,
        }
    }
}

// ── numeric ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct NumPage {
    pub first: f64,
    pub last: f64,
    pub off: u64,
    pub len: u32,
    pub n: u32,
    pub xxh3: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumFooter {
    pub pages: Vec<NumPage>,
    /// Per head cluster: `(min, max)`, or `(inf, -inf)` for a cluster with no
    /// value of this field.
    pub clusters: Vec<(f64, f64)>,
    pub entries: u64,
}

impl NumFooter {
    /// Pages whose value range meets `cond`.
    pub fn pages_for(&self, cond: &Condition) -> Vec<usize> {
        (0..self.pages.len())
            .filter(|&i| cond.overlaps(self.pages[i].first, self.pages[i].last))
            .collect()
    }

    /// Clusters that may hold a row meeting `cond`.
    pub fn clusters_for(&self, cond: &Condition) -> Vec<u32> {
        (0..self.clusters.len())
            .filter(|&c| {
                let (lo, hi) = self.clusters[c];
                lo <= hi && cond.overlaps(lo, hi)
            })
            .map(|c| c as u32)
            .collect()
    }
}

pub struct EncodedNum {
    pub bytes: Vec<u8>,
    pub footer_off: u64,
    pub footer_len: u32,
    pub footer_xxh3: u64,
    pub entries: u64,
}

/// Encode a numeric column from `(value, head cluster, row)` entries over a
/// head of `n_clusters` clusters. NaN is refused: it has no place in an order.
pub fn encode_numeric(mut entries: Vec<(f64, u32, u32)>, n_clusters: usize) -> Result<EncodedNum> {
    ensure!(
        entries.iter().all(|e| !e.0.is_nan()),
        "a NaN value in a numeric column"
    );
    ensure!(
        entries.iter().all(|e| (e.1 as usize) < n_clusters),
        "a numeric entry names a cluster past the head's {n_clusters}"
    );
    entries.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut out =
        Vec::with_capacity(16 + entries.len() * ENTRY + entries.len() / PAGE_ENTRIES * 40);
    out.extend_from_slice(RRN1_MAGIC);
    out.extend_from_slice(&RRN1_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut pages = Vec::new();
    let mut mm = vec![(f64::INFINITY, f64::NEG_INFINITY); n_clusters];
    for chunk in entries.chunks(PAGE_ENTRIES) {
        let off = out.len();
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        for &(v, c, r) in chunk {
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
            let m = &mut mm[c as usize];
            m.0 = m.0.min(v);
            m.1 = m.1.max(v);
        }
        pages.push(NumPage {
            first: chunk[0].0,
            last: chunk[chunk.len() - 1].0,
            off: off as u64,
            len: (out.len() - off) as u32,
            n: chunk.len() as u32,
            xxh3: xxh3_64(&out[off..]),
        });
    }
    let footer_off = out.len();
    out.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for p in &pages {
        out.extend_from_slice(&p.first.to_le_bytes());
        out.extend_from_slice(&p.last.to_le_bytes());
        out.extend_from_slice(&p.off.to_le_bytes());
        out.extend_from_slice(&p.len.to_le_bytes());
        out.extend_from_slice(&p.n.to_le_bytes());
        out.extend_from_slice(&p.xxh3.to_le_bytes());
    }
    out.extend_from_slice(&(n_clusters as u32).to_le_bytes());
    for (lo, hi) in &mm {
        out.extend_from_slice(&lo.to_le_bytes());
        out.extend_from_slice(&hi.to_le_bytes());
    }
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    let footer_len = (out.len() - footer_off) as u32;
    let footer_xxh3 = xxh3_64(&out[footer_off..]);
    out.extend_from_slice(&footer_len.to_le_bytes());
    let d = xxh3_64(&out);
    out.extend_from_slice(&d.to_le_bytes());
    out.extend_from_slice(RRN1_MAGIC);
    Ok(EncodedNum {
        bytes: out,
        footer_off: footer_off as u64,
        footer_len,
        footer_xxh3,
        entries: entries.len() as u64,
    })
}

fn rd_f64(b: &[u8], at: &mut usize) -> Result<f64> {
    let s = b.get(*at..*at + 8).context("truncated numeric footer")?;
    *at += 8;
    Ok(f64::from_le_bytes(s.try_into()?))
}
fn rd_u64(b: &[u8], at: &mut usize) -> Result<u64> {
    let s = b.get(*at..*at + 8).context("truncated numeric footer")?;
    *at += 8;
    Ok(u64::from_le_bytes(s.try_into()?))
}
fn rd_u32(b: &[u8], at: &mut usize) -> Result<u32> {
    let s = b.get(*at..*at + 4).context("truncated numeric footer")?;
    *at += 4;
    Ok(u32::from_le_bytes(s.try_into()?))
}

pub fn decode_numeric_footer(b: &[u8]) -> Result<NumFooter> {
    let mut at = 0;
    let n = rd_u32(b, &mut at)? as usize;
    ensure!(n <= b.len() / 40, "numeric footer declares {n} pages");
    let mut pages = Vec::with_capacity(n);
    for _ in 0..n {
        pages.push(NumPage {
            first: rd_f64(b, &mut at)?,
            last: rd_f64(b, &mut at)?,
            off: rd_u64(b, &mut at)?,
            len: rd_u32(b, &mut at)?,
            n: rd_u32(b, &mut at)?,
            xxh3: rd_u64(b, &mut at)?,
        });
    }
    let nc = rd_u32(b, &mut at)? as usize;
    ensure!(nc <= b.len() / 16, "numeric footer declares {nc} clusters");
    let mut clusters = Vec::with_capacity(nc);
    for _ in 0..nc {
        clusters.push((rd_f64(b, &mut at)?, rd_f64(b, &mut at)?));
    }
    let entries = rd_u64(b, &mut at)?;
    ensure!(at == b.len(), "trailing bytes in a numeric footer");
    Ok(NumFooter {
        pages,
        clusters,
        entries,
    })
}

/// One numeric page's entries.
pub fn decode_numeric_page(b: &[u8]) -> Result<Vec<(f64, u32, u32)>> {
    let mut at = 0;
    let n = rd_u32(b, &mut at)? as usize;
    ensure!(
        b.len() == 4 + n * ENTRY,
        "numeric page of {} bytes for {n} entries",
        b.len()
    );
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push((
            rd_f64(b, &mut at)?,
            rd_u32(b, &mut at)?,
            rd_u32(b, &mut at)?,
        ));
    }
    Ok(out)
}

/// Check a whole numeric object (fsck).
pub fn verify_numeric(b: &[u8]) -> Result<NumFooter> {
    ensure!(b.len() >= 16 + 20, "numeric postings too short");
    ensure!(
        &b[..8] == RRN1_MAGIC && &b[b.len() - 8..] == RRN1_MAGIC,
        "not MVS_RRN1"
    );
    let d_at = b.len() - 16;
    ensure!(
        xxh3_64(&b[..d_at]) == u64::from_le_bytes(b[d_at..d_at + 8].try_into()?),
        "numeric postings digest mismatch"
    );
    let flen = u32::from_le_bytes(b[d_at - 4..d_at].try_into()?) as usize;
    ensure!(flen + 36 <= b.len(), "numeric footer length {flen}");
    let foot = decode_numeric_footer(&b[d_at - 4 - flen..d_at - 4])?;
    let mut prev = f64::NEG_INFINITY;
    for (i, p) in foot.pages.iter().enumerate() {
        let pb = b
            .get(p.off as usize..p.off as usize + p.len as usize)
            .context("numeric page past the object")?;
        ensure!(xxh3_64(pb) == p.xxh3, "numeric page {i} digest mismatch");
        for (v, _, _) in decode_numeric_page(pb)? {
            ensure!(v >= prev, "numeric page {i} out of order");
            prev = v;
        }
    }
    Ok(foot)
}

// ── row 42 part names ─────────────────────────────────────────────────────

/// The universe part: every live row of the vector field, as one `Presence`
/// row set, with the build's opaque paths and completeness.
pub const ROWS_PART: &str = ".rows";

/// The row 42 parts a payload path can have besides its keyword or numeric
/// part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aux {
    /// `Presence`: rows whose path is not null, with the path's census.
    Presence,
    /// `Datetime`: the scalar strings, sorted (`MVS_RRS1`).
    Datetime,
    /// `Tokens`: word stems to rows.
    Tokens,
    /// `Keyword`: the string and bool scalars of a path whose main part is
    /// numeric, as their keyword strings.
    Str,
}

impl Aux {
    pub const ALL: [Aux; 4] = [Aux::Presence, Aux::Datetime, Aux::Tokens, Aux::Str];

    fn tag(self) -> &'static str {
        match self {
            Aux::Presence => ".presence.",
            Aux::Datetime => ".datetime.",
            Aux::Tokens => ".tokens.",
            Aux::Str => ".str.",
        }
    }

    /// The kind a part of this name must have.
    pub fn kind(self) -> crate::v2::segment::meta::PostingsKind {
        use crate::v2::segment::meta::PostingsKind;
        match self {
            Aux::Presence => PostingsKind::Presence,
            Aux::Datetime => PostingsKind::Datetime,
            Aux::Tokens => PostingsKind::Tokens,
            Aux::Str => PostingsKind::Keyword,
        }
    }
}

/// The postings name of `path`'s part of kind `aux`.
pub fn aux_name(aux: Aux, path: &str) -> String {
    format!("{}{path}", aux.tag())
}

/// What a postings name is: `None` for a payload path's own part (and for
/// [`ROWS_PART`]), else the aux kind and the path.
pub fn aux_of(name: &str) -> Option<(Aux, &str)> {
    Aux::ALL
        .iter()
        .find_map(|a| name.strip_prefix(a.tag()).map(|p| (*a, p)))
}

// ── sorted strings ───────────────────────────────────────────────

pub const RRS1_MAGIC: &[u8; 8] = b"MVS_RRS1";
pub const RRS1_VERSION: u32 = 1;
/// A string longer than this is not put in a sorted string column (the
/// build gives such a path none).
pub const RRS1_MAX_STRING: usize = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct StrPage {
    pub first: String,
    pub last: String,
    pub off: u64,
    pub len: u32,
    pub n: u32,
    pub xxh3: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrFooter {
    pub pages: Vec<StrPage>,
    pub entries: u64,
}

impl StrFooter {
    /// Pages whose strings may fall in `[lo, hi]` (each side inclusive or
    /// not; `None` unbounded), in byte order.
    pub fn pages_for(&self, lo: Option<(&str, bool)>, hi: Option<(&str, bool)>) -> Vec<usize> {
        (0..self.pages.len())
            .filter(|&i| {
                let p = &self.pages[i];
                lo.is_none_or(|(l, inc)| {
                    if inc {
                        p.last.as_str() >= l
                    } else {
                        p.last.as_str() > l
                    }
                }) && hi.is_none_or(|(h, inc)| {
                    if inc {
                        p.first.as_str() <= h
                    } else {
                        p.first.as_str() < h
                    }
                })
            })
            .collect()
    }
}

pub struct EncodedStr {
    pub bytes: Vec<u8>,
    pub footer_off: u64,
    pub footer_len: u32,
    pub footer_xxh3: u64,
    pub entries: u64,
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn rd_str(b: &[u8], at: &mut usize) -> Result<String> {
    let l = b.get(*at..*at + 2).context("truncated string column")?;
    let n = u16::from_le_bytes(l.try_into()?) as usize;
    *at += 2;
    let s = b.get(*at..*at + n).context("truncated string column")?;
    *at += n;
    Ok(std::str::from_utf8(s)?.to_string())
}

/// Encode a sorted string column from `(string, head cluster, row)` entries
/// over a head of `n_clusters` clusters.
pub fn encode_strings(
    mut entries: Vec<(String, u32, u32)>,
    n_clusters: usize,
) -> Result<EncodedStr> {
    ensure!(
        entries.iter().all(|e| e.0.len() <= RRS1_MAX_STRING),
        "a string over {RRS1_MAX_STRING} bytes in a sorted string column"
    );
    ensure!(
        entries.iter().all(|e| (e.1 as usize) < n_clusters),
        "a string entry names a cluster past the head's {n_clusters}"
    );
    entries.sort();
    let target = super::runs::PAGE_TARGET;
    let mut out = Vec::new();
    out.extend_from_slice(RRS1_MAGIC);
    out.extend_from_slice(&RRS1_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut pages = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let off = out.len();
        out.extend_from_slice(&0u32.to_le_bytes());
        let start = i;
        let mut size = 4usize;
        while i < entries.len() && (i == start || size + 10 + entries[i].0.len() <= target) {
            let (s, c, r) = &entries[i];
            put_str(&mut out, s);
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
            size += 10 + s.len();
            i += 1;
        }
        let n = (i - start) as u32;
        out[off..off + 4].copy_from_slice(&n.to_le_bytes());
        pages.push(StrPage {
            first: entries[start].0.clone(),
            last: entries[i - 1].0.clone(),
            off: off as u64,
            len: (out.len() - off) as u32,
            n,
            xxh3: xxh3_64(&out[off..]),
        });
    }
    let footer_off = out.len();
    out.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for p in &pages {
        put_str(&mut out, &p.first);
        put_str(&mut out, &p.last);
        out.extend_from_slice(&p.off.to_le_bytes());
        out.extend_from_slice(&p.len.to_le_bytes());
        out.extend_from_slice(&p.n.to_le_bytes());
        out.extend_from_slice(&p.xxh3.to_le_bytes());
    }
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    let footer_len = (out.len() - footer_off) as u32;
    let footer_xxh3 = xxh3_64(&out[footer_off..]);
    out.extend_from_slice(&footer_len.to_le_bytes());
    let d = xxh3_64(&out);
    out.extend_from_slice(&d.to_le_bytes());
    out.extend_from_slice(RRS1_MAGIC);
    Ok(EncodedStr {
        bytes: out,
        footer_off: footer_off as u64,
        footer_len,
        footer_xxh3,
        entries: entries.len() as u64,
    })
}

pub fn decode_strings_footer(b: &[u8]) -> Result<StrFooter> {
    let mut at = 0;
    let n = rd_u32(b, &mut at)? as usize;
    // A page's entry is at least 28 bytes: two 2-byte string lengths, off 8,
    // len 4, n 4 and xxh3 8. A bound of 32 refused valid footers whose pages
    // start and end on short strings (ns_a8dde984f6's face_index, 11-28: 9
    // pages in 282 bytes).
    ensure!(n <= b.len() / 28, "string footer declares {n} pages");
    let mut pages = Vec::with_capacity(n);
    for _ in 0..n {
        pages.push(StrPage {
            first: rd_str(b, &mut at)?,
            last: rd_str(b, &mut at)?,
            off: rd_u64(b, &mut at)?,
            len: rd_u32(b, &mut at)?,
            n: rd_u32(b, &mut at)?,
            xxh3: rd_u64(b, &mut at)?,
        });
    }
    let entries = rd_u64(b, &mut at)?;
    ensure!(at == b.len(), "trailing bytes in a string footer");
    Ok(StrFooter { pages, entries })
}

/// One string page's entries.
pub fn decode_strings_page(b: &[u8]) -> Result<Vec<(String, u32, u32)>> {
    let mut at = 0;
    let n = rd_u32(b, &mut at)? as usize;
    ensure!(n <= b.len() / 10, "string page declares {n} entries");
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let s = rd_str(b, &mut at)?;
        out.push((s, rd_u32(b, &mut at)?, rd_u32(b, &mut at)?));
    }
    ensure!(at == b.len(), "trailing bytes in a string page");
    Ok(out)
}

/// Check a whole `MVS_RRS1` object (fsck): magic, digest, every page's
/// digest, order, and the footer's first and last strings.
pub fn verify_strings(b: &[u8]) -> Result<StrFooter> {
    ensure!(b.len() >= 16 + 20, "string column too short");
    ensure!(
        &b[..8] == RRS1_MAGIC && &b[b.len() - 8..] == RRS1_MAGIC,
        "not MVS_RRS1"
    );
    let d_at = b.len() - 16;
    ensure!(
        xxh3_64(&b[..d_at]) == u64::from_le_bytes(b[d_at..d_at + 8].try_into()?),
        "string column digest mismatch"
    );
    let flen = u32::from_le_bytes(b[d_at - 4..d_at].try_into()?) as usize;
    ensure!(flen + 36 <= b.len(), "string footer length {flen}");
    let foot = decode_strings_footer(&b[d_at - 4 - flen..d_at - 4])?;
    let mut prev: Option<String> = None;
    let mut total = 0u64;
    for (i, p) in foot.pages.iter().enumerate() {
        let pb = b
            .get(p.off as usize..p.off as usize + p.len as usize)
            .context("string page past the object")?;
        ensure!(xxh3_64(pb) == p.xxh3, "string page {i} digest mismatch");
        let es = decode_strings_page(pb)?;
        ensure!(
            es.len() as u32 == p.n && !es.is_empty(),
            "string page {i} count"
        );
        ensure!(
            es[0].0 == p.first && es[es.len() - 1].0 == p.last,
            "string page {i} bounds differ from the footer"
        );
        for (s, _, _) in es {
            ensure!(
                prev.as_deref().is_none_or(|q| q <= s.as_str()),
                "string page {i} out of order"
            );
            prev = Some(s);
            total += 1;
        }
    }
    ensure!(total == foot.entries, "string column entry count");
    Ok(foot)
}

// ── keyword ───────────────────────────────────────────────────────────────

pub const RRK1_MAGIC: &[u8; 8] = b"MVS_RRK1";
pub const RRK1_VERSION: u32 = 1;

pub struct EncodedKeyword {
    /// The `MVS_RRD1` directory.
    pub dir: Vec<u8>,
    /// The `MVS_RRK1` row sets.
    pub body: Vec<u8>,
    pub footer_off: u64,
    pub footer_len: u32,
    pub footer_xxh3: u64,
    pub values: usize,
}

/// The `u64` ordinal of `(head cluster, row)` in a row set.
pub fn ordinal(cluster: u32, row: u32) -> u64 {
    (cluster as u64) << 32 | row as u64
}

/// Build keyword postings from `values` (value to the head ordinal and row of
/// each matching row). A value with no rows is left out.
pub fn encode_keyword(values: &BTreeMap<String, Vec<(u32, u32)>>) -> Result<EncodedKeyword> {
    let mut body = Vec::new();
    body.extend_from_slice(RRK1_MAGIC);
    body.extend_from_slice(&RRK1_VERSION.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    let mut dir = Vec::new();
    let mut foot = Vec::new();
    for (value, rows) in values {
        let mut ords: Vec<u64> = rows.iter().map(|&(c, r)| ordinal(c, r)).collect();
        ords.sort_unstable();
        ords.dedup();
        if ords.is_empty() {
            continue;
        }
        let off = body.len();
        body.extend_from_slice(&(ords.len() as u64).to_le_bytes());
        for o in &ords {
            body.extend_from_slice(&o.to_le_bytes());
        }
        let len = body.len() - off;
        let d = xxh3_64(&body[off..]);
        foot.push((off as u64, ords.len() as u64, d));
        ensure!(
            ords.len() <= u32::MAX as usize,
            "value {value:?} holds {} rows",
            ords.len()
        );
        dir.push(AttrValue {
            value: value.clone(),
            total: ords.len() as u32,
            region_off: off as u64,
            region_len: len as u64,
            list_len: len as u32,
            list_xxh3: d,
        });
    }
    let footer_off = body.len();
    body.extend_from_slice(&(foot.len() as u32).to_le_bytes());
    for (off, n, d) in &foot {
        body.extend_from_slice(&off.to_le_bytes());
        body.extend_from_slice(&n.to_le_bytes());
        body.extend_from_slice(&d.to_le_bytes());
    }
    let footer_len = (body.len() - footer_off) as u32;
    let footer_xxh3 = xxh3_64(&body[footer_off..]);
    body.extend_from_slice(&footer_len.to_le_bytes());
    let d = xxh3_64(&body);
    body.extend_from_slice(&d.to_le_bytes());
    body.extend_from_slice(RRK1_MAGIC);
    Ok(EncodedKeyword {
        values: dir.len(),
        dir: encode_attr_dir(&dir),
        body,
        footer_off: footer_off as u64,
        footer_len,
        footer_xxh3,
    })
}

/// One value's row set (its section, digest already checked by the fetch):
/// sorted ordinals.
pub fn decode_row_set(b: &[u8]) -> Result<Vec<u64>> {
    let mut at = 0;
    let n = rd_u64(b, &mut at)? as usize;
    ensure!(
        b.len() == 8 + n * 8,
        "row set of {} bytes for {n} rows",
        b.len()
    );
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(rd_u64(b, &mut at)?);
    }
    Ok(out)
}

/// Check a whole `MVS_RRK1` object against its directory (fsck): magic,
/// digest, every section's digest, order and count. Returns each value's
/// ordinals in directory order.
pub fn verify_keyword(body: &[u8], dir: &[AttrValue]) -> Result<Vec<Vec<u64>>> {
    ensure!(body.len() >= 16 + 24, "keyword row sets too short");
    ensure!(
        &body[..8] == RRK1_MAGIC && &body[body.len() - 8..] == RRK1_MAGIC,
        "not MVS_RRK1"
    );
    let d_at = body.len() - 16;
    ensure!(
        xxh3_64(&body[..d_at]) == u64::from_le_bytes(body[d_at..d_at + 8].try_into()?),
        "keyword row sets digest mismatch"
    );
    let flen = u32::from_le_bytes(body[d_at - 4..d_at].try_into()?) as usize;
    let f0 = d_at - 4 - flen;
    let mut at = f0;
    let n = rd_u32(body, &mut at)? as usize;
    ensure!(
        n == dir.len(),
        "row sets hold {n} values, the directory {}",
        dir.len()
    );
    let mut out = Vec::with_capacity(n);
    for v in dir {
        let (off, cnt, d) = (
            rd_u64(body, &mut at)?,
            rd_u64(body, &mut at)?,
            rd_u64(body, &mut at)?,
        );
        ensure!(
            off == v.region_off && cnt == v.total as u64 && d == v.list_xxh3,
            "row set of {:?} disagrees with the directory",
            v.value
        );
        let sec = body
            .get(off as usize..off as usize + v.region_len as usize)
            .context("row set past the object")?;
        ensure!(
            xxh3_64(sec) == d,
            "row set of {:?} digest mismatch",
            v.value
        );
        let ords = decode_row_set(sec)?;
        ensure!(
            ords.windows(2).all(|w| w[0] < w[1]),
            "row set of {:?} unsorted",
            v.value
        );
        out.push(ords);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sorted string column of short strings (ns_a8dde984f6, 11-28: its
    /// compactor refused the column's own footer, "string footer declares 9
    /// pages"). A page's footer entry is 28 bytes plus its first and last
    /// strings, so with one-byte strings 9 pages take 4 + 9 x 30 + 8 = 282
    /// bytes, which a bound of a page per 32 bytes refuses.
    #[test]
    fn a_short_string_column_reads_its_own_footer() {
        let entries: Vec<(String, u32, u32)> = (0..16_000u32)
            .map(|i| (((b'a' + (i % 26) as u8) as char).to_string(), 0, i))
            .collect();
        let e = encode_strings(entries, 1).unwrap();
        let fb = &e.bytes[e.footer_off as usize..e.footer_off as usize + e.footer_len as usize];
        let foot = decode_strings_footer(fb).unwrap();
        assert!(foot.pages.len() >= 9, "{} pages", foot.pages.len());
        assert!(
            foot.pages.len() > fb.len() / 32,
            "the footer must sit past the old bound"
        );
        assert_eq!(foot.entries, 16_000);
        assert_eq!(verify_strings(&e.bytes).unwrap(), foot);
    }

    #[test]
    fn numeric_column_round_trips_and_prunes() {
        let entries: Vec<(f64, u32, u32)> = (0..5_000u32)
            .map(|i| ((i % 997) as f64 * 1.5, i % 7, i))
            .collect();
        let e = encode_numeric(entries.clone(), 8).unwrap();
        let foot = verify_numeric(&e.bytes).unwrap();
        assert_eq!(foot.entries, 5_000);
        assert!(foot.pages.len() > 4);
        let fb = &e.bytes[e.footer_off as usize..e.footer_off as usize + e.footer_len as usize];
        assert_eq!(xxh3_64(fb), e.footer_xxh3);
        assert_eq!(decode_numeric_footer(fb).unwrap(), foot);
        // Cluster 7 holds nothing: pruned whatever the range.
        let any = Condition::Range { lo: None, hi: None };
        assert_eq!(foot.clusters_for(&any), (0..7).collect::<Vec<_>>());
        let cond = Condition::Range {
            lo: Some((100.0, true)),
            hi: Some((101.0, false)),
        };
        let mut got = Vec::new();
        for p in foot.pages_for(&cond) {
            let pg = &foot.pages[p];
            let b = &e.bytes[pg.off as usize..pg.off as usize + pg.len as usize];
            got.extend(
                decode_numeric_page(b)
                    .unwrap()
                    .into_iter()
                    .filter(|x| cond.admits(x.0)),
            );
        }
        let mut want: Vec<_> = entries.into_iter().filter(|x| cond.admits(x.0)).collect();
        want.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        assert_eq!(got, want);
        assert!(!want.is_empty());
        assert!(encode_numeric(vec![(f64::NAN, 0, 0)], 1).is_err());
    }
}
