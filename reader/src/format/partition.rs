//! Partition blob parsing, MSF-SPEC § 3.4.
//!
//! Written against the CORRECTED byte table (2026-09-02, the format review). The previous
//! table called these blobs "headerless" and put `partition_id` at offset 0,
//! which shifted every field by 8 and swapped the vectors and deleted-set
//! sections. Anything built from it read garbage, which is the whole reason this
//! parser exists as an independent second reader rather than as a wrapper.
//!
//! ```text
//! 0            magic        LIRE_P\0\x02 (v2), \x03 (v3), \x04 (v4) or \x05 (v5), 8 bytes
//! 8            partition_id u32le
//! 12           dim          u32le
//! 16           centroid     dim x f32le
//! 16 + dim*4   n_live       u32le
//! 20 + dim*4   point ids    n_live x (id_len u16le + id bytes)   VARIABLE
//! then, in order:
//!   deleted set  count u32le, then count x row-offset u32le
//!   raw vectors  has_vec u8; if 1, n_live x dim x f32le (v2, v5) or f16le (v3, v4)
//!   PQ codes     has_pq  u8; if 1, pq_m u16le, then n_live x pq_m x u8
//!   RaBitQ (v4, v5) flag u8 = 1, len u32le, then the codes payload
//! ```
//!
//! Nothing past `20 + dim*4` is seekable: the id section is variable-length, so
//! reaching any later section means walking every id. That is a property of the
//! format, not of this parser, and it is why a ranged read can validate a blob's
//! identity and routing but never its contents.

use anyhow::{bail, Context, Result};

/// The fixed prefix every blob starts with, before the variable id section.
pub const FIXED_PREFIX_WITHOUT_CENTROID: usize = 16;

/// Blob format version, discriminated by the magic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlobVersion {
    /// v3's layout with exact f32 raw vectors. Written by the shard for every
    /// partition without RaBitQ codes since the f16 reload fix (f16 raw made a reloaded
    /// vector differ from the written one).
    V2,
    /// Vectors (f16) and/or PQ codes.
    V3,
    /// Adds the RaBitQ section. Written only when RaBitQ codes ship, so a
    /// vec/pq-only blob stays readable by an older binary.
    V4,
    /// v4's layout with exact f32 raw vectors.
    V5,
}

impl BlobVersion {
    /// Bytes per raw vector component.
    pub fn raw_component_bytes(self) -> usize {
        match self {
            BlobVersion::V2 | BlobVersion::V5 => 4,
            BlobVersion::V3 | BlobVersion::V4 => 2,
        }
    }

    /// Whether a RaBitQ section may follow the PQ section.
    pub fn has_rabitq_section(self) -> bool {
        matches!(self, BlobVersion::V4 | BlobVersion::V5)
    }
}

impl BlobVersion {
    fn from_magic(magic: &[u8]) -> Result<Self> {
        match magic {
            b"LIRE_P\0\x02" => Ok(BlobVersion::V2),
            b"LIRE_P\0\x03" => Ok(BlobVersion::V3),
            b"LIRE_P\0\x04" => Ok(BlobVersion::V4),
            b"LIRE_P\0\x05" => Ok(BlobVersion::V5),
            other => bail!(
                "unknown partition blob magic {:?} — refusing rather than guessing a layout. \
                 MSF-SPEC § 3.4 reader rule: refuse unknown section layouts rather than skip them",
                String::from_utf8_lossy(other)
            ),
        }
    }
}

/// What a partition blob declares about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct PartitionBlob {
    pub version: BlobVersion,
    pub partition_id: u32,
    pub dim: u32,
    pub centroid: Vec<f32>,
    /// Point ids in row order. `n_live` of them.
    pub point_ids: Vec<String>,
    /// Row offsets marked deleted. Normally EMPTY at rest: compact-on-export
    /// compact-on-export drops dead rows at serialization. A non-empty set means
    /// the blob predates compaction or was written by a path that skipped it.
    pub deleted_rows: Vec<u32>,
    pub has_raw_vectors: bool,
    pub has_pq_codes: bool,
    pub pq_m: Option<u16>,
    pub has_rabitq: bool,
}

impl PartitionBlob {
    /// Rows that are live: ids minus the deleted set. This is the left-hand side
    /// of invariant I1.
    pub fn live_rows(&self) -> usize {
        self.point_ids.len().saturating_sub(self.deleted_rows.len())
    }
}

struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(b: &'a [u8]) -> Self {
        Cursor { b, at: 0 }
    }

    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .with_context(|| format!("offset overflow reading {what}"))?;
        if end > self.b.len() {
            bail!(
                "truncated blob: needed {n} bytes for {what} at offset {}, only {} remain",
                self.at,
                self.b.len().saturating_sub(self.at)
            );
        }
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u8(&mut self, what: &str) -> Result<u8> {
        Ok(self.take(1, what)?[0])
    }

    fn u16le(&mut self, what: &str) -> Result<u16> {
        let s = self.take(2, what)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32le(&mut self, what: &str) -> Result<u32> {
        let s = self.take(4, what)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
}

/// The bytes a ranged read needs to establish a blob's identity, routing and
/// live count: magic, id, dim, centroid, `n_live`.
///
/// Callers that only need to route do not have to fetch the whole blob, which at
/// the cert scale is the difference between a header read and ~1GB.
pub fn ranged_prefix_len(dim: u32) -> usize {
    20 + (dim as usize) * 4
}

/// Parse the fixed header. Cheap, and works on a ranged read of
/// `ranged_prefix_len(dim)` bytes once `dim` is known from the manifest.
pub fn parse_header(bytes: &[u8]) -> Result<(BlobVersion, u32, u32, Vec<f32>, u32)> {
    let mut c = Cursor::new(bytes);
    let version = BlobVersion::from_magic(c.take(8, "magic")?)?;
    let partition_id = c.u32le("partition_id")?;
    let dim = c.u32le("dim")?;
    // A corrupt dim would ask for an enormous allocation before any other check
    // could fire, so it is bounded here rather than trusted. 65,536 is far above
    // any embedding this format carries.
    if dim == 0 || dim > 65_536 {
        bail!("implausible dim {dim} in partition {partition_id} — refusing to allocate on it");
    }
    let mut centroid = Vec::with_capacity(dim as usize);
    let raw = c.take((dim as usize) * 4, "centroid")?;
    for chunk in raw.chunks_exact(4) {
        centroid.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let n_live = c.u32le("n_live")?;
    Ok((version, partition_id, dim, centroid, n_live))
}

/// Parse a whole partition blob.
pub fn parse(bytes: &[u8]) -> Result<PartitionBlob> {
    let (version, partition_id, dim, centroid, n_live) = parse_header(bytes)?;
    let mut c = Cursor::new(bytes);
    c.at = ranged_prefix_len(dim);

    // The id section is the reason nothing later is seekable.
    let mut point_ids = Vec::with_capacity(n_live.min(1_000_000) as usize);
    for i in 0..n_live {
        let len = c.u16le("point id length")? as usize;
        let raw = c.take(len, "point id")?;
        point_ids.push(String::from_utf8_lossy(raw).into_owned());
        debug_assert!(i < n_live);
    }

    let deleted_count = c.u32le("deleted count")?;
    let mut deleted_rows = Vec::with_capacity(deleted_count.min(1_000_000) as usize);
    for _ in 0..deleted_count {
        deleted_rows.push(c.u32le("deleted row offset")?);
    }

    let has_raw_vectors = c.u8("has_vec")? == 1;
    if has_raw_vectors {
        // f32 in v2 and v5, f16 in v3 and v4.
        c.take(
            (n_live as usize) * (dim as usize) * version.raw_component_bytes(),
            "raw vectors",
        )?;
    }

    let has_pq_codes = c.u8("has_pq")? == 1;
    let mut pq_m = None;
    if has_pq_codes {
        let m = c.u16le("pq_m")?;
        pq_m = Some(m);
        c.take((n_live as usize) * (m as usize), "pq codes")?;
    }

    // v3 blobs end here. A v4 blob carries the RaBitQ section; a v3 one that has
    // trailing bytes is a layout this build does not know, and § 3.4's reader
    // rule is to refuse rather than skip.
    let mut has_rabitq = false;
    if version.has_rabitq_section() {
        let flag = c.u8("rabitq flag")?;
        if flag == 1 {
            has_rabitq = true;
            let len = c.u32le("rabitq length")? as usize;
            c.take(len, "rabitq codes")?;
        }
    }
    if c.at != bytes.len() {
        bail!(
            "partition {partition_id}: {} trailing bytes after the last known section \
             (parsed {} of {}) — refusing rather than skipping an unknown layout",
            bytes.len() - c.at,
            c.at,
            bytes.len()
        );
    }

    Ok(PartitionBlob {
        version,
        partition_id,
        dim,
        centroid,
        point_ids,
        deleted_rows,
        has_raw_vectors,
        has_pq_codes,
        pq_m,
        has_rabitq,
    })
}
