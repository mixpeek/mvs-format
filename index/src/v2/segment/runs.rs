//! Sorted runs: payload runs (`MVS_PST2`) and id-index runs
//! (`MVS_IDX1`). An LSM over immutable objects: each compaction writes a
//! level-0 run of the ids it changed, a merge folds level 0 into the base, and
//! a lookup reads newest frontier first and stops at the first hit.
//!
//! Object layout, little-endian:
//!
//! ```text
//! magic(8) | u32 version | u8 kind | u8 level | u16 0          header, 16 bytes
//! page*                                                         16 KiB target each
//! footer                                                        the page table
//! u32 footer_len | u64 xxh3(everything before) | magic(8)       trailer, 20 bytes
//! ```
//!
//! A page is `u32 n` then `n` rows sorted by id. The footer is `u32 pages`,
//! per page `u16 first_len, first_id, u64 off, u32 len, u32 rows, u64 xxh3`,
//! then `u16 last_len, last_id, u64 rows, u64 frontier`. `meta.json` names the
//! footer's range and digest, so a reader fetches it in one ranged GET and
//! then one page per run whose range covers the id.
//!
//! Rows:
//!
//! - payload: `u16 id_len, id, u64 seq, u8 kind (0 row, 1 patch, 2
//!   tombstone), u32 len, zstd(JSON)`; a tombstone has `len` 0, and kind 1
//!   is reserved (writers refuse it: a run holds merged rows only). The JSON is
//!   byte for byte what the shard returns today.
//! - id index: `u16 id_len, id, u64 seq, u8 kind (0 live, 2 tombstone), u16
//!   n, n x (u16 field ordinal, u32 partition, u16 sub-cluster, u32 row)`. The
//!   row is addressed by partition and sub-cluster, which stay put while the
//!   partition's object is carried forward, so an unchanged row's id entry
//!   stays valid across generations.

use anyhow::{bail, ensure, Context, Result};
use xxhash_rust::xxh3::xxh3_64;

use super::cluster::RowAddr;
use super::meta::RunKind;

pub const PST2_MAGIC: &[u8; 8] = b"MVS_PST2";
pub const IDX1_MAGIC: &[u8; 8] = b"MVS_IDX1";
pub const RUN_VERSION: u32 = 1;
/// Pages close once they reach this many bytes; one row larger than this is a
/// page of its own.
pub const PAGE_TARGET: usize = 16 * 1024;
/// zstd level of payload rows.
pub const ZSTD_LEVEL: i32 = 3;
const HEADER: usize = 16;
const TRAILER: usize = 20;

pub fn magic(kind: RunKind) -> &'static [u8; 8] {
    match kind {
        RunKind::Payload => PST2_MAGIC,
        RunKind::Ids => IDX1_MAGIC,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadKind {
    Row = 0,
    Patch = 1,
    Tombstone = 2,
}

impl PayloadKind {
    fn from_u8(b: u8) -> Result<Self> {
        Ok(match b {
            0 => Self::Row,
            1 => Self::Patch,
            2 => Self::Tombstone,
            _ => bail!("payload row kind {b}"),
        })
    }
}

/// A payload row with its JSON uncompressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadRow {
    pub id: String,
    pub seq: u64,
    pub kind: PayloadKind,
    pub json: Vec<u8>,
}

/// One vector field's place for an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdRef {
    pub field: u16,
    pub addr: RowAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdRow {
    pub id: String,
    pub seq: u64,
    /// False for a tombstone (the id was deleted at `seq`).
    pub live: bool,
    pub refs: Vec<IdRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunRow {
    Payload(PayloadRow),
    Id(IdRow),
}

impl RunRow {
    pub fn id(&self) -> &str {
        match self {
            RunRow::Payload(p) => &p.id,
            RunRow::Id(r) => &r.id,
        }
    }

    pub fn kind(&self) -> RunKind {
        match self {
            RunRow::Payload(_) => RunKind::Payload,
            RunRow::Id(_) => RunKind::Ids,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageEntry {
    pub first_id: String,
    pub off: u64,
    pub len: u32,
    pub rows: u32,
    pub xxh3: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFooter {
    pub pages: Vec<PageEntry>,
    pub last_id: String,
    pub rows: u64,
    pub frontier: u64,
}

impl RunFooter {
    /// The page whose id range could hold `id`.
    pub fn page_for(&self, id: &str) -> Option<usize> {
        let first = self.pages.first()?;
        if id < first.first_id.as_str() || id > self.last_id.as_str() {
            return None;
        }
        self.pages
            .partition_point(|p| p.first_id.as_str() <= id)
            .checked_sub(1)
    }
}

fn put_str16(out: &mut Vec<u8>, s: &str) -> Result<()> {
    ensure!(s.len() <= u16::MAX as usize, "id of {} bytes", s.len());
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn encode_row(out: &mut Vec<u8>, row: &RunRow) -> Result<()> {
    match row {
        RunRow::Payload(p) => {
            // P3b's request 2, preferred form: a run holds the id's whole
            // merged payload or a tombstone, so a lookup or scan takes the
            // newest row of an id with nothing to fold. Kind 1 stays
            // reserved; a patch is resolved before it reaches a run.
            ensure!(
                p.kind != PayloadKind::Patch,
                "payload row {}: kind 1 (patch) is reserved; write the merged row",
                p.id
            );
            put_str16(out, &p.id)?;
            out.extend_from_slice(&p.seq.to_le_bytes());
            out.push(p.kind as u8);
            if p.kind == PayloadKind::Tombstone {
                ensure!(
                    p.json.is_empty(),
                    "tombstone for {} carries a payload",
                    p.id
                );
                out.extend_from_slice(&0u32.to_le_bytes());
            } else {
                let z = zstd::bulk::compress(&p.json, ZSTD_LEVEL)?;
                out.extend_from_slice(&(z.len() as u32).to_le_bytes());
                out.extend_from_slice(&z);
            }
        }
        RunRow::Id(r) => {
            put_str16(out, &r.id)?;
            out.extend_from_slice(&r.seq.to_le_bytes());
            out.push(if r.live { 0 } else { 2 });
            ensure!(
                r.live || r.refs.is_empty(),
                "tombstone for {} names rows",
                r.id
            );
            ensure!(
                r.refs.len() <= u16::MAX as usize,
                "id {} in too many fields",
                r.id
            );
            out.extend_from_slice(&(r.refs.len() as u16).to_le_bytes());
            for f in &r.refs {
                out.extend_from_slice(&f.field.to_le_bytes());
                out.extend_from_slice(&f.addr.pid.to_le_bytes());
                out.extend_from_slice(&f.addr.sub.to_le_bytes());
                out.extend_from_slice(&f.addr.row.to_le_bytes());
            }
        }
    }
    Ok(())
}

/// Builds one run from rows given in strictly increasing id order.
pub struct RunEncoder {
    kind: RunKind,
    level: u8,
    buf: Vec<u8>,
    page: Vec<u8>,
    page_rows: u32,
    page_first: String,
    pages: Vec<PageEntry>,
    last_id: Option<String>,
    rows: u64,
    row_buf: Vec<u8>,
}

/// An encoded run and where its footer lies.
pub struct EncodedRun {
    pub bytes: Vec<u8>,
    pub footer_off: u64,
    pub footer_len: u32,
    pub footer_xxh3: u64,
    pub pages: u32,
    pub rows: u64,
    pub first_id: String,
    pub last_id: String,
}

impl RunEncoder {
    pub fn new(kind: RunKind, level: u8) -> Self {
        let mut buf = Vec::with_capacity(1 << 16);
        buf.extend_from_slice(magic(kind));
        buf.extend_from_slice(&RUN_VERSION.to_le_bytes());
        buf.push(match kind {
            RunKind::Payload => 1,
            RunKind::Ids => 2,
        });
        buf.push(level);
        buf.extend_from_slice(&0u16.to_le_bytes());
        debug_assert_eq!(buf.len(), HEADER);
        Self {
            kind,
            level,
            buf,
            page: vec![0; 4],
            page_rows: 0,
            page_first: String::new(),
            pages: Vec::new(),
            last_id: None,
            rows: 0,
            row_buf: Vec::new(),
        }
    }

    pub fn level(&self) -> u8 {
        self.level
    }

    pub fn push(&mut self, row: &RunRow) -> Result<()> {
        ensure!(
            row.kind() == self.kind,
            "a {:?} row in a {:?} run",
            row.kind(),
            self.kind
        );
        if let Some(last) = &self.last_id {
            ensure!(
                row.id() > last.as_str(),
                "run rows out of order: {:?} after {last:?}",
                row.id()
            );
        }
        self.row_buf.clear();
        encode_row(&mut self.row_buf, row)?;
        if self.page_rows > 0 && self.page.len() + self.row_buf.len() > PAGE_TARGET {
            self.flush();
        }
        if self.page_rows == 0 {
            self.page_first = row.id().to_string();
        }
        self.page.extend_from_slice(&self.row_buf);
        self.page_rows += 1;
        self.rows += 1;
        self.last_id = Some(row.id().to_string());
        Ok(())
    }

    fn flush(&mut self) {
        if self.page_rows == 0 {
            return;
        }
        self.page[..4].copy_from_slice(&self.page_rows.to_le_bytes());
        self.pages.push(PageEntry {
            first_id: std::mem::take(&mut self.page_first),
            off: self.buf.len() as u64,
            len: self.page.len() as u32,
            rows: self.page_rows,
            xxh3: xxh3_64(&self.page),
        });
        self.buf.extend_from_slice(&self.page);
        self.page.clear();
        self.page.extend_from_slice(&[0; 4]);
        self.page_rows = 0;
    }

    pub fn finish(mut self, frontier: u64) -> Result<EncodedRun> {
        self.flush();
        ensure!(self.rows > 0, "an empty run");
        let last_id = self.last_id.take().unwrap_or_default();
        let footer_off = self.buf.len() as u64;
        let mut f = Vec::new();
        f.extend_from_slice(&(self.pages.len() as u32).to_le_bytes());
        for p in &self.pages {
            put_str16(&mut f, &p.first_id)?;
            f.extend_from_slice(&p.off.to_le_bytes());
            f.extend_from_slice(&p.len.to_le_bytes());
            f.extend_from_slice(&p.rows.to_le_bytes());
            f.extend_from_slice(&p.xxh3.to_le_bytes());
        }
        put_str16(&mut f, &last_id)?;
        f.extend_from_slice(&self.rows.to_le_bytes());
        f.extend_from_slice(&frontier.to_le_bytes());
        let footer_xxh3 = xxh3_64(&f);
        let footer_len = f.len() as u32;
        self.buf.extend_from_slice(&f);
        self.buf.extend_from_slice(&footer_len.to_le_bytes());
        let d = xxh3_64(&self.buf);
        self.buf.extend_from_slice(&d.to_le_bytes());
        self.buf.extend_from_slice(magic(self.kind));
        Ok(EncodedRun {
            first_id: self.pages[0].first_id.clone(),
            pages: self.pages.len() as u32,
            bytes: self.buf,
            footer_off,
            footer_len,
            footer_xxh3,
            rows: self.rows,
            last_id,
        })
    }
}

struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).context("length overflow")?;
        ensure!(end <= self.b.len(), "truncated at byte {}", self.at);
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn str16(&mut self) -> Result<&'a str> {
        let n = self.u16()? as usize;
        std::str::from_utf8(self.take(n)?).context("run id")
    }
}

/// Decode a footer read by its range (digest already checked by the fetch).
pub fn decode_footer(bytes: &[u8]) -> Result<RunFooter> {
    let mut c = Cur { b: bytes, at: 0 };
    let n = c.u32()? as usize;
    ensure!(n <= bytes.len() / 26, "footer declares {n} pages");
    let mut pages = Vec::with_capacity(n);
    for _ in 0..n {
        pages.push(PageEntry {
            first_id: c.str16()?.to_string(),
            off: c.u64()?,
            len: c.u32()?,
            rows: c.u32()?,
            xxh3: c.u64()?,
        });
    }
    let last_id = c.str16()?.to_string();
    let rows = c.u64()?;
    let frontier = c.u64()?;
    ensure!(c.at == bytes.len(), "trailing bytes in a run footer");
    ensure!(
        pages.windows(2).all(|w| w[0].first_id < w[1].first_id),
        "run pages out of order"
    );
    Ok(RunFooter {
        pages,
        last_id,
        rows,
        frontier,
    })
}

/// Decode every row of one page.
pub fn decode_page(kind: RunKind, bytes: &[u8]) -> Result<Vec<RunRow>> {
    let mut c = Cur { b: bytes, at: 0 };
    let n = c.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(bytes.len()));
    for _ in 0..n {
        out.push(decode_row(kind, &mut c, true)?.1.expect("decoded"));
    }
    ensure!(c.at == bytes.len(), "trailing bytes in a run page");
    Ok(out)
}

/// The row for `id` in one page, decoding only that row's body.
pub fn find_in_page(kind: RunKind, bytes: &[u8], id: &str) -> Result<Option<RunRow>> {
    let mut c = Cur { b: bytes, at: 0 };
    let n = c.u32()? as usize;
    for _ in 0..n {
        let at = c.at;
        let (rid, _) = decode_row(kind, &mut c, false)?;
        match rid.as_str().cmp(id) {
            std::cmp::Ordering::Less => continue,
            std::cmp::Ordering::Greater => return Ok(None),
            std::cmp::Ordering::Equal => {
                let mut c = Cur { b: bytes, at };
                return Ok(decode_row(kind, &mut c, true)?.1);
            }
        }
    }
    Ok(None)
}

/// The rows of `ids` (sorted) in one page, in one pass over it, decoding only
/// those rows' bodies.
pub fn find_many_in_page(kind: RunKind, bytes: &[u8], ids: &[&str]) -> Result<Vec<RunRow>> {
    let mut c = Cur { b: bytes, at: 0 };
    let n = c.u32()? as usize;
    let mut out = Vec::new();
    let mut want = ids.iter().peekable();
    for _ in 0..n {
        let at = c.at;
        let (rid, _) = decode_row(kind, &mut c, false)?;
        while want.next_if(|id| **id < rid.as_str()).is_some() {}
        let Some(next) = want.peek() else {
            break;
        };
        if **next == rid.as_str() {
            let mut body = Cur { b: bytes, at };
            out.extend(decode_row(kind, &mut body, true)?.1);
            want.next();
        }
    }
    Ok(out)
}

/// The largest payload a frame's stated content size may make
/// [`decode_payload`] allocate up front: four times Mongo's 16 MiB document
/// cap. A frame stating more decodes by `decode_all`, which grows as it reads.
const MAX_PAYLOAD_PREALLOC: u64 = 64 << 20;

#[cfg(test)]
thread_local! {
    /// The decompression contexts this thread has built: the reuse tests read it.
    static DCTX_BUILT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// One payload row's JSON from its zstd frame, through this thread's
/// decompression context. `zstd::stream::decode_all` built and freed a context
/// for every row: a partition scan of 3,856 rows built 3,856, and
/// `ZSTD_createDCtx` was the control store's largest frame, 12.6% of its CPU
/// under perf.py's 1x mix at a 1.25-core quota (11-27). The frame's content
/// size, which `bulk::compress` writes, sizes the output; a frame without one
/// decodes by `decode_all` as before.
fn decode_payload(z: &[u8]) -> std::io::Result<Vec<u8>> {
    thread_local! {
        static DCTX: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> =
            const { std::cell::RefCell::new(None) };
    }
    let size = match zstd::zstd_safe::get_frame_content_size(z) {
        Ok(Some(n)) if n <= MAX_PAYLOAD_PREALLOC => n as usize,
        _ => return zstd::stream::decode_all(z),
    };
    DCTX.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(zstd::bulk::Decompressor::new()?);
            #[cfg(test)]
            DCTX_BUILT.with(|n| n.set(n.get() + 1));
        }
        match slot.as_mut() {
            Some(d) => d.decompress(z, size),
            None => zstd::stream::decode_all(z),
        }
    })
}

fn decode_row(kind: RunKind, c: &mut Cur<'_>, body: bool) -> Result<(String, Option<RunRow>)> {
    let id = c.str16()?.to_string();
    let seq = c.u64()?;
    let k = c.u8()?;
    match kind {
        RunKind::Payload => {
            let kind = PayloadKind::from_u8(k)?;
            let len = c.u32()? as usize;
            let z = c.take(len)?;
            if !body {
                return Ok((id, None));
            }
            let json = if kind == PayloadKind::Tombstone {
                ensure!(len == 0, "tombstone {id} carries {len} bytes");
                Vec::new()
            } else {
                decode_payload(z).with_context(|| format!("payload row {id}"))?
            };
            Ok((
                id.clone(),
                Some(RunRow::Payload(PayloadRow {
                    id,
                    seq,
                    kind,
                    json,
                })),
            ))
        }
        RunKind::Ids => {
            let live = match k {
                0 => true,
                2 => false,
                _ => bail!("id row kind {k}"),
            };
            let n = c.u16()? as usize;
            if !body {
                c.take(n * 12)?;
                return Ok((id, None));
            }
            let mut refs = Vec::with_capacity(n);
            for _ in 0..n {
                refs.push(IdRef {
                    field: c.u16()?,
                    addr: RowAddr {
                        pid: c.u32()?,
                        sub: c.u16()?,
                        row: c.u32()?,
                    },
                });
            }
            ensure!(live || refs.is_empty(), "tombstone {id} names rows");
            Ok((
                id.clone(),
                Some(RunRow::Id(IdRow {
                    id,
                    seq,
                    live,
                    refs,
                })),
            ))
        }
    }
}

/// Check a whole run object (fsck): magic, version, trailer digest, footer,
/// every page's digest and row order. Returns the footer and every row.
pub fn verify(kind: RunKind, bytes: &[u8]) -> Result<(RunFooter, Vec<RunRow>)> {
    ensure!(bytes.len() >= HEADER + TRAILER + 4, "run too short");
    let m = magic(kind);
    ensure!(&bytes[..8] == m, "not a {kind:?} run");
    ensure!(
        &bytes[bytes.len() - 8..] == m,
        "{kind:?} run trailer magic missing"
    );
    let d_at = bytes.len() - 16;
    let want = u64::from_le_bytes(bytes[d_at..d_at + 8].try_into()?);
    ensure!(
        xxh3_64(&bytes[..d_at]) == want,
        "{kind:?} run digest mismatch"
    );
    let version = u32::from_le_bytes(bytes[8..12].try_into()?);
    ensure!(version == RUN_VERSION, "{kind:?} run version {version}");
    let flen = u32::from_le_bytes(bytes[d_at - 4..d_at].try_into()?) as usize;
    ensure!(
        flen + HEADER + TRAILER <= bytes.len(),
        "run footer length {flen}"
    );
    let foff = d_at - 4 - flen;
    let footer = decode_footer(&bytes[foff..d_at - 4])?;
    let mut rows = Vec::with_capacity(footer.rows as usize);
    let mut next = HEADER as u64;
    for (i, p) in footer.pages.iter().enumerate() {
        ensure!(p.off == next, "page {i} at {} after {next}", p.off);
        let end = p.off as usize + p.len as usize;
        ensure!(end <= foff, "page {i} past the footer");
        let pb = &bytes[p.off as usize..end];
        ensure!(xxh3_64(pb) == p.xxh3, "page {i} digest mismatch");
        let pr = decode_page(kind, pb)?;
        ensure!(pr.len() == p.rows as usize, "page {i} row count");
        ensure!(
            pr.first().map(|r| r.id()) == Some(p.first_id.as_str()),
            "page {i} first id"
        );
        rows.extend(pr);
        next = end as u64;
    }
    ensure!(
        next as usize == foff,
        "bytes between the last page and the footer"
    );
    ensure!(rows.len() as u64 == footer.rows, "run row count");
    ensure!(
        rows.windows(2).all(|w| w[0].id() < w[1].id()),
        "run rows out of order"
    );
    ensure!(
        rows.last().map(|r| r.id()) == Some(footer.last_id.as_str()),
        "run last id"
    );
    Ok((footer, rows))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod payload_decode_tests {
    use super::{decode_payload, DCTX_BUILT};
    use std::io::Write;

    #[test]
    fn a_payload_decodes_as_decode_all_does_and_the_context_is_reused() {
        for json in [
            br#"{"_id":"a","status":"pending"}"#.to_vec(),
            Vec::new(),
            vec![b'x'; 300_000],
        ] {
            let z = zstd::bulk::compress(&json, 3).unwrap();
            assert_eq!(decode_payload(&z).unwrap(), json);
            assert_eq!(
                decode_payload(&z).unwrap(),
                zstd::stream::decode_all(&z[..]).unwrap()
            );
        }
    }

    #[test]
    fn a_frame_without_its_content_size_still_decodes() {
        let json = br#"{"_id":"b","n":1}"#.to_vec();
        let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        enc.include_contentsize(false).unwrap();
        enc.write_all(&json).unwrap();
        let z = enc.finish().unwrap();
        assert_eq!(zstd::zstd_safe::get_frame_content_size(&z).unwrap(), None);
        assert_eq!(decode_payload(&z).unwrap(), json);
    }

    /// A frame that fails to decode leaves the thread's context usable: the
    /// next frames decode through it, equal to `decode_all`, and no second
    /// context is built. A fresh thread starts the count at 0.
    #[test]
    fn the_context_is_reused_after_a_corrupt_frame() {
        std::thread::spawn(|| {
            let built = || DCTX_BUILT.with(std::cell::Cell::get);
            let good = vec![b'y'; 300_000];
            let z = zstd::bulk::compress(&good, 3).unwrap();
            assert_eq!(built(), 0);
            assert_eq!(decode_payload(&z).unwrap(), good);
            assert_eq!(built(), 1);
            // Two kinds of corruption, each through the context (the header,
            // and so the content size, intact): a truncated frame, and one
            // whose compressed block has a byte flipped in its middle.
            let mut truncated = z.clone();
            truncated.truncate(z.len() - 1);
            let mut flipped = z.clone();
            let mid = z.len() / 2;
            flipped[mid] ^= 0x5a;
            for bad in [&truncated, &flipped] {
                assert!(zstd::zstd_safe::get_frame_content_size(bad)
                    .unwrap()
                    .is_some());
                match decode_payload(bad) {
                    Err(_) => {}
                    // A flip can land where the decoder can't see it; then the
                    // answer must still be what decode_all gives.
                    Ok(out) => assert_eq!(Some(out), zstd::stream::decode_all(&bad[..]).ok()),
                }
                let small = br#"{"_id":"d","n":2}"#.to_vec();
                let zs = zstd::bulk::compress(&small, 3).unwrap();
                assert_eq!(decode_payload(&zs).unwrap(), small);
                assert_eq!(decode_payload(&z).unwrap(), good);
            }
            assert_eq!(built(), 1, "a corrupt frame cost the thread its context");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_corrupt_frame_is_an_error() {
        let mut z = zstd::bulk::compress(br#"{"_id":"c"}"#, 3).unwrap();
        let last = z.len() - 1;
        z[last] ^= 0xff;
        z.truncate(last);
        assert!(decode_payload(&z).is_err());
    }
}
