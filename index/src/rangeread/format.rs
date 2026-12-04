//! Byte layouts of the range-read layout (`GS12-4.29-RANGE-READ-LAYOUT-DESIGN.md`
//! sections 4.2 and 4.3). Little-endian throughout. Pure functions: no I/O.

use anyhow::{bail, ensure, Context, Result};
use xxhash_rust::xxh3::xxh3_64;

pub const OBJECT_MAGIC: &[u8; 8] = b"MVS_RRC2";
pub const OBJECT_FOOTER_MAGIC: &[u8; 8] = b"MVS_RRF2";
pub const HEAD_MAGIC: &[u8; 8] = b"MVS_RRH1";
pub const HEAD_VERSION: u32 = 4;

/// The two-level head (V5-HEAD-DESIGN.md): the head holds one coarse centroid
/// per object and the clusters live in fixed-length rows of a `fine.bin` beside
/// it, read only for the objects a query opens. Readers read versions 2 to 5.
pub const HEAD_VERSION_TWO_LEVEL: u32 = 5;

/// Object flag: rerank rows are f16 (`dim * 2` bytes) followed by the row's id.
pub const FLAG_F16_RERANK: u32 = 1;
/// Object flag: the code sections carry RaBitQ sign codes.
pub const FLAG_RABITQ: u32 = 2;

/// Metric codes in the head.
pub const METRIC_COSINE: u32 = 0;
pub const METRIC_L2: u32 = 1;
pub const METRIC_IP: u32 = 2;

/// Bytes of one cluster entry in the head and in an object's footer.
const CLUSTER_ENTRY_BYTES: usize = 4 + 8 + 4 + 8 + 4 + 8 + 4 + 8 + 4 + 4 + 8;

/// One sub-cluster's place inside its object, as the head and the object's
/// footer both record it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterRef {
    /// Index into the head's object list (0 in an object's own footer).
    pub object: u32,
    /// The code section: `n`, `n x bpv` sign bits, `n` f32 norms.
    pub code_off: u64,
    pub code_len: u32,
    /// The ids section: `n + 1` u32 offsets, then the id bytes. Read by the
    /// writer and by fsck, never by a query.
    pub ids_off: u64,
    pub ids_len: u32,
    /// The SQ4 section: `n` rows of [`sq4_row_bytes`], the 4-bit scalar
    /// quantisation the attribute postings of the range-read layout copy from. Read by the
    /// writer, never by a query.
    pub sq_off: u64,
    pub sq_len: u32,
    /// The rerank rows, `row_bytes` apart: f16 vector, u16 id length, id bytes
    /// padded to the cluster's longest id.
    pub rerank_off: u64,
    pub row_bytes: u32,
    pub n: u32,
    /// xxh3-64 of the code section bytes.
    pub code_xxh3: u64,
}

impl ClusterRef {
    fn put(&self, out: &mut Vec<u8>) {
        put_u32(out, self.object);
        put_u64(out, self.code_off);
        put_u32(out, self.code_len);
        put_u64(out, self.ids_off);
        put_u32(out, self.ids_len);
        put_u64(out, self.sq_off);
        put_u32(out, self.sq_len);
        put_u64(out, self.rerank_off);
        put_u32(out, self.row_bytes);
        put_u32(out, self.n);
        put_u64(out, self.code_xxh3);
    }

    fn get(c: &mut Cursor<'_>) -> Result<Self> {
        Ok(ClusterRef {
            object: c.u32()?,
            code_off: c.u64()?,
            code_len: c.u32()?,
            ids_off: c.u64()?,
            ids_len: c.u32()?,
            sq_off: c.u64()?,
            sq_len: c.u32()?,
            rerank_off: c.u64()?,
            row_bytes: c.u32()?,
            n: c.u32()?,
            code_xxh3: c.u64()?,
        })
    }
}

/// One cluster object as the head names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectRef {
    /// Relative to the shard prefix (`blobs/rr/...`).
    pub key: String,
    pub size: u64,
    /// xxh3-64 of the whole object.
    pub xxh3: u64,
    /// Relative key of the LIRE partition blob the object was built from, so
    /// the next generation reuses the object while that blob is unchanged.
    pub src_key: String,
}

/// The decoded head of one dense index's range-read layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub dim: u32,
    pub metric: u32,
    pub default_nprobe: u32,
    /// The WAL seq the layout covers (the generation's capture frontier).
    pub frontier: u64,
    pub objects: Vec<ObjectRef>,
    pub clusters: Vec<ClusterRef>,
    /// `clusters.len() x dim` centroids, f32 in memory, quantised with a
    /// per-centroid scale on the wire at `centroid_bits` (8 or 4).
    pub centroids: Vec<f32>,
    pub centroid_bits: u32,
    /// The field's technique tags ([`super::tags`]). Version 4 heads carry
    /// them; an earlier head reads as its version's v1 defaults.
    pub tags: super::tags::FieldTags,
    /// Version 5: the coarse level. `clusters` and `centroids` are then empty
    /// until a reader reads the fine rows it needs ([`decode_fine_rows`]).
    pub two_level: Option<TwoLevel>,
}

/// The coarse level of a version 5 head: one group per object, each naming its
/// run of fine rows (the object's clusters, in head order).
#[derive(Clone, Debug, PartialEq)]
pub struct TwoLevel {
    /// The fine rows' object, relative to the shard prefix.
    pub fine_key: String,
    /// Bytes of one fine row ([`fine_row_bytes`]).
    pub row_bytes: u32,
    pub groups: Vec<Group>,
    /// `groups.len() x dim` coarse centroids, int8 on the wire.
    pub coarse: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The group's first cluster index and count: its fine rows are rows
    /// `first .. first + n` of `fine.bin`.
    pub first: u32,
    pub n: u32,
    /// Rows and code-section bytes under the group, for budgets and counts.
    pub rows: u64,
    pub code_bytes: u64,
}

impl Head {
    pub fn centroid(&self, c: usize) -> &[f32] {
        let d = self.dim as usize;
        &self.centroids[c * d..(c + 1) * d]
    }

    /// Rows the layout indexes, whichever level holds its clusters.
    pub fn total_rows(&self) -> u64 {
        match &self.two_level {
            Some(t) => t.groups.iter().map(|g| g.rows).sum(),
            None => self.clusters.iter().map(|c| c.n as u64).sum(),
        }
    }

    pub fn coarse_centroid(&self, g: usize) -> &[f32] {
        let d = self.dim as usize;
        let t = self.two_level.as_ref().expect("a two-level head");
        &t.coarse[g * d..(g + 1) * d]
    }
}

/// Bytes of one fine row: the cluster's entry, its int8 centroid (an f32 scale
/// and `dim` int8) and the xxh3-64 of both.
pub fn fine_row_bytes(dim: usize) -> usize {
    CLUSTER_ENTRY_BYTES + 4 + dim + 8
}

/// Encode a version 5 head for `h` (whose `clusters` and `centroids` are the
/// full set, in object order) and its fine rows. Every object is one group;
/// its coarse centroid is the normalised mean of its clusters' centroids.
pub fn encode_head_two_level(h: &Head, fine_key: &str) -> (Vec<u8>, Vec<u8>) {
    let d = h.dim as usize;
    let mut fine = Vec::with_capacity(h.clusters.len() * fine_row_bytes(d));
    for (i, c) in h.clusters.iter().enumerate() {
        let at = fine.len();
        c.put(&mut fine);
        put_centroid_i8(&mut fine, h.centroid(i));
        let digest = xxh3_64(&fine[at..]);
        put_u64(&mut fine, digest);
    }
    let mut groups: Vec<(Group, Vec<f32>)> = Vec::with_capacity(h.objects.len());
    let mut i = 0usize;
    for o in 0..h.objects.len() {
        let first = i;
        let mut mean = vec![0.0f32; d];
        let (mut rows, mut code_bytes) = (0u64, 0u64);
        while i < h.clusters.len() && h.clusters[i].object as usize == o {
            for (m, x) in mean.iter_mut().zip(h.centroid(i)) {
                *m += x;
            }
            rows += h.clusters[i].n as u64;
            code_bytes += h.clusters[i].code_len as u64;
            i += 1;
        }
        let norm = mean.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            mean.iter_mut().for_each(|x| *x /= norm);
        }
        groups.push((
            Group {
                first: first as u32,
                n: (i - first) as u32,
                rows,
                code_bytes,
            },
            mean,
        ));
    }
    debug_assert_eq!(i, h.clusters.len(), "clusters in object order");
    let mut out = Vec::new();
    out.extend_from_slice(HEAD_MAGIC);
    put_u32(&mut out, HEAD_VERSION_TWO_LEVEL);
    put_u32(&mut out, h.dim);
    put_u32(&mut out, h.metric);
    put_u32(&mut out, h.clusters.len() as u32);
    put_u32(&mut out, h.objects.len() as u32);
    put_u32(&mut out, h.default_nprobe);
    put_u64(&mut out, h.frontier);
    put_u32(&mut out, 8);
    let mut tags = h.tags.clone();
    tags.insert("centroids", "i8");
    tags.insert("head", "two_level");
    out.extend_from_slice(&(tags.0.len() as u16).to_le_bytes());
    for (k, v) in &tags.0 {
        for t in [k, v] {
            out.extend_from_slice(&(t.len() as u16).to_le_bytes());
            out.extend_from_slice(t.as_bytes());
        }
    }
    for o in &h.objects {
        for s in [&o.key, &o.src_key] {
            out.extend_from_slice(&(s.len() as u16).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        put_u64(&mut out, o.size);
        put_u64(&mut out, o.xxh3);
    }
    out.extend_from_slice(&(fine_key.len() as u16).to_le_bytes());
    out.extend_from_slice(fine_key.as_bytes());
    put_u32(&mut out, fine_row_bytes(d) as u32);
    for (g, mean) in &groups {
        put_u32(&mut out, g.first);
        put_u32(&mut out, g.n);
        put_u64(&mut out, g.rows);
        put_u64(&mut out, g.code_bytes);
        put_centroid_i8(&mut out, mean);
    }
    let digest = xxh3_64(&out);
    put_u64(&mut out, digest);
    (out, fine)
}

/// Decode group `group`'s fine rows `bytes` (a run of whole rows starting at
/// cluster `first`) into their entries and centroids. Each row is checked
/// against its digest, and must name object `group` (a group is an object), so
/// a fine.bin paired with the wrong head is refused, which a row's own digest
/// cannot catch.
/// The version 4 view of a version 5 head with every fine row (`fine`, the
/// whole of its `fine.bin`): what the writer reuses objects from. A version 4
/// head is returned as it is.
pub fn expand_two_level(h: &Head, fine: &[u8]) -> Result<Head> {
    let Some(tl) = &h.two_level else {
        return Ok(h.clone());
    };
    let (rb, d) = (tl.row_bytes as usize, h.dim as usize);
    let (mut clusters, mut centroids) = (Vec::new(), Vec::new());
    for (g, grp) in tl.groups.iter().enumerate() {
        let (s0, len) = (grp.first as usize * rb, grp.n as usize * rb);
        ensure!(
            s0 + len <= fine.len(),
            "fine rows of group {g} lie past the {} bytes of {}",
            fine.len(),
            tl.fine_key
        );
        for (cl, cent) in decode_fine_rows(&fine[s0..s0 + len], d, grp.first as usize, g)? {
            clusters.push(cl);
            centroids.extend(cent);
        }
    }
    Ok(Head {
        clusters,
        centroids,
        two_level: None,
        ..h.clone()
    })
}

pub fn decode_fine_rows(
    bytes: &[u8],
    dim: usize,
    first: usize,
    group: usize,
) -> Result<Vec<(ClusterRef, Vec<f32>)>> {
    let rb = fine_row_bytes(dim);
    ensure!(bytes.len() % rb == 0, "fine rows are not whole rows");
    let mut out = Vec::with_capacity(bytes.len() / rb);
    for (i, row) in bytes.chunks_exact(rb).enumerate() {
        let (body, tail) = row.split_at(rb - 8);
        let want = u64::from_le_bytes(tail.try_into()?);
        ensure!(
            xxh3_64(body) == want,
            "fine row of cluster {} digest mismatch",
            first + i
        );
        let mut c = Cursor::new(body);
        let cl = ClusterRef::get(&mut c)?;
        ensure!(
            cl.object as usize == group,
            "fine row of cluster {} names object {}, its group is {group}",
            first + i,
            cl.object
        );
        let scale = c.f32()?;
        let q = c.take(dim)?;
        out.push((
            cl,
            q.iter()
                .map(|&b| (b as i8) as f32 * scale / 127.0)
                .collect(),
        ));
    }
    Ok(out)
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// A cursor over a byte slice that refuses to read past its end.
pub struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Cursor { buf, pos: 0 }
    }
    pub fn pos(&self) -> usize {
        self.pos
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).context("length overflow")?;
        ensure!(
            end <= self.buf.len(),
            "unexpected end at offset {}",
            self.pos
        );
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
    }
}

/// A centroid as int8 with one f32 scale: `x ~ scale * q / 127`.
fn put_centroid_i8(out: &mut Vec<u8>, c: &[f32]) {
    let scale = c.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    out.extend_from_slice(&scale.to_le_bytes());
    for &x in c {
        let q = if scale > 0.0 {
            (x / scale * 127.0).round().clamp(-127.0, 127.0) as i8
        } else {
            0
        };
        out.push(q as u8);
    }
}

/// `c` as an int8 head stores and decodes it (the centroid packed residual
/// codes are encoded against, so the reader's `<q, c>` is the writer's).
pub fn centroid_i8(c: &[f32]) -> Vec<f32> {
    let mut b = Vec::with_capacity(c.len() + 4);
    put_centroid_i8(&mut b, c);
    let scale = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    b[4..]
        .iter()
        .map(|&q| (q as i8) as f32 * scale / 127.0)
        .collect()
}

/// A centroid at 4 bits a component: `x ~ (level - 7.5) * scale / 7.5`. It only
/// ranks clusters, and it halves the head against int8.
fn put_centroid_q4(out: &mut Vec<u8>, c: &[f32]) {
    let scale = c.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    out.extend_from_slice(&scale.to_le_bytes());
    let level = |x: f32| -> u8 {
        if scale > 0.0 {
            (x / scale * 7.5 + 7.5).round().clamp(0.0, 15.0) as u8
        } else {
            8
        }
    };
    for pair in c.chunks(2) {
        out.push(level(pair[0]) | (pair.get(1).map(|&x| level(x)).unwrap_or(0) << 4));
    }
}

/// Encode a head. The last 8 bytes are the xxh3-64 of everything before them.
pub fn encode_head(h: &Head) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(HEAD_MAGIC);
    put_u32(&mut out, HEAD_VERSION);
    put_u32(&mut out, h.dim);
    put_u32(&mut out, h.metric);
    put_u32(&mut out, h.clusters.len() as u32);
    put_u32(&mut out, h.objects.len() as u32);
    put_u32(&mut out, h.default_nprobe);
    put_u64(&mut out, h.frontier);
    put_u32(&mut out, h.centroid_bits);
    out.extend_from_slice(&(h.tags.0.len() as u16).to_le_bytes());
    for (k, v) in &h.tags.0 {
        for t in [k, v] {
            out.extend_from_slice(&(t.len() as u16).to_le_bytes());
            out.extend_from_slice(t.as_bytes());
        }
    }
    for o in &h.objects {
        for s in [&o.key, &o.src_key] {
            out.extend_from_slice(&(s.len() as u16).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        put_u64(&mut out, o.size);
        put_u64(&mut out, o.xxh3);
    }
    for c in &h.clusters {
        c.put(&mut out);
    }
    for c in 0..h.clusters.len() {
        if h.centroid_bits == 4 {
            put_centroid_q4(&mut out, h.centroid(c));
        } else {
            put_centroid_i8(&mut out, h.centroid(c));
        }
    }
    let digest = xxh3_64(&out);
    put_u64(&mut out, digest);
    out
}

/// Decode a head, refusing on a bad magic, an unknown version or a digest
/// mismatch.
pub fn decode_head(bytes: &[u8]) -> Result<Head> {
    decode_head_for(bytes, "(unnamed)")
}

/// [`decode_head`], naming `field` in a refusal of an unknown layout tag.
pub fn decode_head_for(bytes: &[u8], field: &str) -> Result<Head> {
    decode_head_upto(bytes, field, HEAD_VERSION_TWO_LEVEL)
}

/// [`decode_head_for`] reading versions 2 to `max_version`: a build that
/// reads only up to `max_version` refuses a newer head by its version, before
/// it parses anything else (how a reader built before version 5 meets one).
pub fn decode_head_upto(bytes: &[u8], field: &str, max_version: u32) -> Result<Head> {
    ensure!(
        bytes.len() >= 48,
        "range-read head too short ({} bytes)",
        bytes.len()
    );
    let (body, tail) = bytes.split_at(bytes.len() - 8);
    let want = u64::from_le_bytes(tail.try_into()?);
    let got = xxh3_64(body);
    ensure!(
        want == got,
        "range-read head digest mismatch: recorded {want:016x}, computed {got:016x}"
    );
    let mut c = Cursor::new(body);
    ensure!(c.take(8)? == HEAD_MAGIC, "not a range-read head");
    let version = c.u32()?;
    if !(2..=max_version).contains(&version) {
        bail!("range-read head version {version}, this build reads 2 to {max_version}");
    }
    let dim = c.u32()?;
    let metric = c.u32()?;
    let n_clusters = c.u32()? as usize;
    let n_objects = c.u32()? as usize;
    let default_nprobe = c.u32()?;
    let frontier = c.u64()?;
    // Version 2 heads carry int8 centroids and no bits field.
    let centroid_bits = if version >= 3 { c.u32()? } else { 8 };
    ensure!(
        centroid_bits == 8 || centroid_bits == 4,
        "range-read head declares {centroid_bits}-bit centroids"
    );
    let tags = if version >= 4 {
        let n = c.u16()? as usize;
        let mut map = std::collections::BTreeMap::new();
        for _ in 0..n {
            let mut kv = Vec::with_capacity(2);
            for _ in 0..2 {
                let len = c.u16()? as usize;
                kv.push(String::from_utf8(c.take(len)?.to_vec()).context("layout tag")?);
            }
            let v = kv.pop().unwrap_or_default();
            map.insert(kv.pop().unwrap_or_default(), v);
        }
        super::tags::FieldTags(map)
    } else {
        super::tags::FieldTags::v1_defaults(version)
    };
    tags.validate(field)?;
    let want = if centroid_bits == 4 { "q4" } else { "i8" };
    let two_level = version == HEAD_VERSION_TWO_LEVEL;
    ensure!(
        tags.get("head")
            .is_none_or(|t| t == if two_level { "two_level" } else { "one_level" }),
        "range-read head for {field} is version {version} and its tags say head={:?}",
        tags.get("head")
    );
    ensure!(
        tags.get("centroids").is_none_or(|t| t == want),
        "range-read head for {field} stores {centroid_bits}-bit centroids and its tags say {:?}",
        tags.get("centroids")
    );
    let mut objects = Vec::with_capacity(n_objects.min(1 << 20));
    for _ in 0..n_objects {
        let mut strs = Vec::with_capacity(2);
        for _ in 0..2 {
            let len = c.u16()? as usize;
            strs.push(String::from_utf8(c.take(len)?.to_vec()).context("object key")?);
        }
        let src_key = strs.pop().unwrap_or_default();
        let key = strs.pop().unwrap_or_default();
        objects.push(ObjectRef {
            key,
            src_key,
            size: c.u64()?,
            xxh3: c.u64()?,
        });
    }
    if version == HEAD_VERSION_TWO_LEVEL {
        ensure!(centroid_bits == 8, "a two-level head holds int8 centroids");
        let len = c.u16()? as usize;
        let fine_key = String::from_utf8(c.take(len)?.to_vec()).context("fine key")?;
        let row_bytes = c.u32()?;
        let d = dim as usize;
        ensure!(
            row_bytes as usize == fine_row_bytes(d),
            "fine rows of {row_bytes} bytes for {d} dimensions"
        );
        let mut groups = Vec::with_capacity(n_objects);
        let mut coarse = Vec::with_capacity(n_objects * d);
        let mut next = 0u32;
        for _ in 0..n_objects {
            let g = Group {
                first: c.u32()?,
                n: c.u32()?,
                rows: c.u64()?,
                code_bytes: c.u64()?,
            };
            ensure!(g.first == next, "groups are not one run of clusters");
            next = g.first + g.n;
            let scale = c.f32()?;
            let q = c.take(d)?;
            coarse.extend(q.iter().map(|&b| (b as i8) as f32 * scale / 127.0));
            groups.push(g);
        }
        ensure!(
            next as usize == n_clusters,
            "groups cover {next} of {n_clusters} clusters"
        );
        ensure!(c.pos() == body.len(), "trailing bytes in range-read head");
        return Ok(Head {
            dim,
            metric,
            default_nprobe,
            frontier,
            objects,
            clusters: Vec::new(),
            centroids: Vec::new(),
            centroid_bits,
            tags,
            two_level: Some(TwoLevel {
                fine_key,
                row_bytes,
                groups,
                coarse,
            }),
        });
    }
    ensure!(
        n_clusters.saturating_mul(CLUSTER_ENTRY_BYTES) <= body.len(),
        "head declares {n_clusters} clusters"
    );
    let mut clusters = Vec::with_capacity(n_clusters);
    for _ in 0..n_clusters {
        let cl = ClusterRef::get(&mut c)?;
        ensure!(
            (cl.object as usize) < n_objects,
            "cluster names object {} of {n_objects}",
            cl.object
        );
        clusters.push(cl);
    }
    let d = dim as usize;
    let mut centroids = Vec::with_capacity(n_clusters * d);
    for _ in 0..n_clusters {
        let scale = c.f32()?;
        if centroid_bits == 4 {
            let q = c.take(d.div_ceil(2))?;
            let step = scale / 7.5;
            for i in 0..d {
                let b = q[i / 2];
                let level = if i % 2 == 0 { b & 0x0f } else { b >> 4 };
                centroids.push((level as f32 - 7.5) * step);
            }
        } else {
            let q = c.take(d)?;
            centroids.extend(q.iter().map(|&b| (b as i8) as f32 * scale / 127.0));
        }
    }
    ensure!(c.pos() == body.len(), "trailing bytes in range-read head");
    Ok(Head {
        dim,
        metric,
        default_nprobe,
        frontier,
        objects,
        clusters,
        centroids,
        centroid_bits,
        tags,
        two_level: None,
    })
}

/// A decoded code section: RaBitQ sign bits and norms for `n` rows.
#[derive(Clone, Debug)]
pub struct CodeSection {
    pub n: usize,
    pub bits: Vec<u8>,
    pub norms_sq: Vec<f32>,
}

/// Encode one code section: `n`, `n x bpv` code bytes, `n` norms.
pub fn encode_code_section(bits: &[u8], norms_sq: &[f32]) -> Vec<u8> {
    let n = norms_sq.len();
    let mut out = Vec::with_capacity(4 + bits.len() + n * 4);
    put_u32(&mut out, n as u32);
    out.extend_from_slice(bits);
    for &x in norms_sq {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// Decode one code section with `bpv` code bytes a row. Returns the section
/// and how many bytes it took.
pub fn decode_code_section(bytes: &[u8], bpv: usize) -> Result<(CodeSection, usize)> {
    let mut c = Cursor::new(bytes);
    let n = c.u32()? as usize;
    ensure!(
        n.saturating_mul(bpv + 4) + 4 <= bytes.len(),
        "code section declares {n} rows in {} bytes",
        bytes.len()
    );
    let bits = c.take(n * bpv)?.to_vec();
    let mut norms_sq = Vec::with_capacity(n);
    for _ in 0..n {
        norms_sq.push(c.f32()?);
    }
    Ok((CodeSection { n, bits, norms_sq }, c.pos()))
}

/// Encode an ids section: `n + 1` u32 offsets, then the id bytes.
pub fn encode_ids_section(ids: &[&str]) -> Vec<u8> {
    let mut out =
        Vec::with_capacity((ids.len() + 1) * 4 + ids.iter().map(|s| s.len()).sum::<usize>());
    let mut off = 0u32;
    put_u32(&mut out, 0);
    for id in ids {
        off += id.len() as u32;
        put_u32(&mut out, off);
    }
    for id in ids {
        out.extend_from_slice(id.as_bytes());
    }
    out
}

/// Decode an ids section of `n` ids.
pub fn decode_ids_section(bytes: &[u8], n: usize) -> Result<Vec<String>> {
    let mut c = Cursor::new(bytes);
    let mut offs = Vec::with_capacity(n + 1);
    for _ in 0..=n {
        offs.push(c.u32()? as usize);
    }
    let id_bytes = c.take(*offs.last().unwrap_or(&0))?;
    let mut ids = Vec::with_capacity(n);
    for w in offs.windows(2) {
        ensure!(w[0] <= w[1] && w[1] <= id_bytes.len(), "bad id offsets");
        ids.push(String::from_utf8(id_bytes[w[0]..w[1]].to_vec()).context("point id")?);
    }
    Ok(ids)
}

/// The rerank row stride for `dim` and ids of at most `max_id` bytes.
pub fn row_bytes(dim: usize, max_id: usize) -> usize {
    dim * 2 + 2 + max_id
}

/// Encode one rerank row into `out`: f16 vector, u16 id length, id, padding.
pub fn put_rerank_row(out: &mut Vec<u8>, v: &[f32], id: &str, max_id: usize) {
    for &x in v {
        out.extend_from_slice(&half::f16::from_f32(x).to_le_bytes());
    }
    out.extend_from_slice(&(id.len() as u16).to_le_bytes());
    out.extend_from_slice(id.as_bytes());
    out.resize(out.len() + (max_id - id.len()), 0);
}

/// Decode one rerank row of `dim` dimensions into `v`; returns its id.
pub fn read_rerank_row(row: &[u8], dim: usize, v: &mut [f32]) -> Result<String> {
    ensure!(row.len() >= dim * 2 + 2, "rerank row too short");
    f16_le_to_f32(&row[..dim * 2], &mut v[..dim]);
    let len = u16::from_le_bytes([row[dim * 2], row[dim * 2 + 1]]) as usize;
    let id = row
        .get(dim * 2 + 2..dim * 2 + 2 + len)
        .context("rerank row id past the row")?;
    Ok(String::from_utf8(id.to_vec()).context("point id")?)
}

/// `src`'s little-endian f16 values into `dst`, as many as both hold. With
/// F16C, eight per instruction: `half`'s per-value `to_f32` calls an
/// out-of-line F16C helper for each value (it cannot inline into code built
/// without the feature), and that loop was half of a warm read's CPU.
pub fn f16_le_to_f32(src: &[u8], dst: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("f16c") && std::is_x86_feature_detected!("avx") {
        // SAFETY: the CPU has F16C and AVX, checked above.
        unsafe { f16_le_to_f32_f16c(src, dst) };
        return;
    }
    for (d, b) in dst.iter_mut().zip(src.chunks_exact(2)) {
        *d = half::f16::from_le_bytes([b[0], b[1]]).to_f32();
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx,f16c")]
unsafe fn f16_le_to_f32_f16c(src: &[u8], dst: &mut [f32]) {
    use std::arch::x86_64::{__m128i, _mm256_cvtph_ps, _mm256_storeu_ps, _mm_loadu_si128};
    let n = dst.len().min(src.len() / 2);
    let mut i = 0;
    while i + 8 <= n {
        // SAFETY: lanes i..i + 8 are inside both slices; the loads and
        // stores are unaligned.
        unsafe {
            let h = _mm_loadu_si128(src.as_ptr().add(2 * i).cast::<__m128i>());
            _mm256_storeu_ps(dst.as_mut_ptr().add(i), _mm256_cvtph_ps(h));
        }
        i += 8;
    }
    for j in i..n {
        dst[j] = half::f16::from_le_bytes([src[2 * j], src[2 * j + 1]]).to_f32();
    }
}

/// Bytes of one SQ4 row: scale f32, norm f32, `dim` 4-bit levels.
pub fn sq4_row_bytes(dim: usize) -> usize {
    8 + dim.div_ceil(2)
}

/// Encode one SQ4 row: each component as a level 0..=15 of `(level - 7.5) *
/// scale / 7.5`, where `scale` is the row's largest magnitude, plus the row's
/// exact norm so cosine divides by the true length.
pub fn put_sq4_row(out: &mut Vec<u8>, v: &[f32]) {
    let scale = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    out.extend_from_slice(&scale.to_le_bytes());
    out.extend_from_slice(&norm.to_le_bytes());
    let level = |x: f32| -> u8 {
        if scale > 0.0 {
            (x / scale * 7.5 + 7.5).round().clamp(0.0, 15.0) as u8
        } else {
            8
        }
    };
    for pair in v.chunks(2) {
        let lo = level(pair[0]);
        let hi = pair.get(1).map(|&x| level(x)).unwrap_or(0);
        out.push(lo | (hi << 4));
    }
}

/// The dot product of `query` with an SQ4 row, and the row's norm.
pub fn sq4_dot(query: &[f32], row: &[u8]) -> (f32, f32) {
    let scale = f32::from_le_bytes([row[0], row[1], row[2], row[3]]);
    let norm = f32::from_le_bytes([row[4], row[5], row[6], row[7]]);
    let step = scale / 7.5;
    let mut acc = 0.0f32;
    let mut qsum = 0.0f32;
    for (i, &b) in row[8..].iter().enumerate() {
        let j = 2 * i;
        if let Some(&q) = query.get(j) {
            acc += q * (b & 0x0f) as f32;
            qsum += q;
        }
        if let Some(&q) = query.get(j + 1) {
            acc += q * (b >> 4) as f32;
            qsum += q;
        }
    }
    ((acc - 7.5 * qsum) * step, norm)
}

/// One sub-cluster's sections, ready to place in an object.
pub struct SubClusterBytes {
    pub code: Vec<u8>,
    pub ids: Vec<u8>,
    pub sq: Vec<u8>,
    pub rerank: Vec<u8>,
    pub row_bytes: u32,
    pub n: u32,
}

/// Lay out one cluster object: header, every code section, every ids section,
/// every SQ4 section, every rerank section, footer index. Returns the bytes and each
/// sub-cluster's offsets (with `object` left at 0 for the caller to set).
pub fn encode_object(pid: u32, dim: u32, subs: &[SubClusterBytes]) -> (Vec<u8>, Vec<ClusterRef>) {
    let mut out = Vec::new();
    out.extend_from_slice(OBJECT_MAGIC);
    put_u32(&mut out, pid);
    put_u32(&mut out, dim);
    put_u32(&mut out, subs.len() as u32);
    put_u32(&mut out, FLAG_F16_RERANK | FLAG_RABITQ);
    let mut refs: Vec<ClusterRef> = subs
        .iter()
        .map(|s| ClusterRef {
            object: 0,
            code_off: 0,
            code_len: s.code.len() as u32,
            ids_off: 0,
            ids_len: s.ids.len() as u32,
            sq_off: 0,
            sq_len: s.sq.len() as u32,
            rerank_off: 0,
            row_bytes: s.row_bytes,
            n: s.n,
            code_xxh3: xxh3_64(&s.code),
        })
        .collect();
    for (s, r) in subs.iter().zip(refs.iter_mut()) {
        r.code_off = out.len() as u64;
        out.extend_from_slice(&s.code);
    }
    for (s, r) in subs.iter().zip(refs.iter_mut()) {
        r.ids_off = out.len() as u64;
        out.extend_from_slice(&s.ids);
    }
    for (s, r) in subs.iter().zip(refs.iter_mut()) {
        r.sq_off = out.len() as u64;
        out.extend_from_slice(&s.sq);
    }
    for (s, r) in subs.iter().zip(refs.iter_mut()) {
        r.rerank_off = out.len() as u64;
        out.extend_from_slice(&s.rerank);
    }
    let footer_start = out.len();
    for r in &refs {
        r.put(&mut out);
    }
    put_u32(&mut out, subs.len() as u32);
    let footer_len = (out.len() - footer_start) as u32 + 4 + 8 + 8;
    put_u32(&mut out, footer_len);
    let digest = xxh3_64(&out);
    put_u64(&mut out, digest);
    out.extend_from_slice(OBJECT_FOOTER_MAGIC);
    (out, refs)
}

/// Validate a whole cluster object on its own (fsck): magic, footer, digest,
/// and every code section's digest. Returns the sub-cluster refs it holds.
pub fn verify_object(bytes: &[u8]) -> Result<Vec<ClusterRef>> {
    ensure!(bytes.len() >= 48, "cluster object too short");
    ensure!(&bytes[..8] == OBJECT_MAGIC, "not a cluster object");
    ensure!(
        &bytes[bytes.len() - 8..] == OBJECT_FOOTER_MAGIC,
        "cluster object footer magic missing"
    );
    let digest_at = bytes.len() - 16;
    let want = u64::from_le_bytes(bytes[digest_at..digest_at + 8].try_into()?);
    ensure!(
        want == xxh3_64(&bytes[..digest_at]),
        "cluster object digest mismatch"
    );
    let footer_len = u32::from_le_bytes(bytes[digest_at - 4..digest_at].try_into()?) as usize;
    ensure!(
        footer_len + 24 <= bytes.len(),
        "cluster object footer length {footer_len} too large"
    );
    let footer_start = bytes.len() - footer_len;
    let mut c_hdr = Cursor::new(&bytes[8..24]);
    let _pid = c_hdr.u32()?;
    let _dim = c_hdr.u32()?;
    let n_sub = c_hdr.u32()? as usize;
    let mut c = Cursor::new(&bytes[footer_start..digest_at - 4]);
    let mut refs = Vec::with_capacity(n_sub);
    for _ in 0..n_sub {
        let r = ClusterRef::get(&mut c)?;
        let end = r.code_off as usize + r.code_len as usize;
        ensure!(end <= footer_start, "code section past the footer");
        ensure!(
            xxh3_64(&bytes[r.code_off as usize..end]) == r.code_xxh3,
            "code section digest mismatch at {}",
            r.code_off
        );
        refs.push(r);
    }
    ensure!(
        c.u32()? as usize == n_sub,
        "footer count disagrees with header"
    );
    Ok(refs)
}

/// The live rows of one LIRE partition blob (MSF-SPEC 3.4): external ids and
/// f32 vectors (decoded from the blob's f16). `None` for vectors when the blob
/// carries no raw section, which a range-read layout cannot be built from.
pub struct PartitionRows {
    pub pid: u32,
    pub dim: usize,
    pub ids: Vec<String>,
    pub vectors: Option<Vec<f32>>,
}

/// Parse the prefix of a LIRE partition blob through its raw-vector section.
/// The blob's member digest footer and any compression must already be
/// stripped. Deleted rows are dropped.
pub fn parse_partition_rows(bytes: &[u8]) -> Result<PartitionRows> {
    let mut c = Cursor::new(bytes);
    let magic = c.take(8)?;
    let f16 = match magic {
        b"LIRE_P\x00\x03" | b"LIRE_P\x00\x04" => true,
        // v5: v4's layout with exact f32 raw vectors.
        b"LIRE_P\x00\x02" | b"LIRE_P\x00\x05" => false,
        _ => bail!("not a LIRE partition blob"),
    };
    let pid = c.u32()?;
    let dim = c.u32()? as usize;
    c.take(dim * 4)?; // centroid
    let n = c.u32()? as usize;
    ensure!(n <= bytes.len() / 2, "partition declares {n} rows");
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        let len = c.u16()? as usize;
        ids.push(String::from_utf8(c.take(len)?.to_vec()).context("point id")?);
    }
    let n_del = c.u32()? as usize;
    ensure!(
        n_del <= bytes.len() / 4,
        "partition declares {n_del} deleted rows"
    );
    let mut deleted = std::collections::HashSet::with_capacity(n_del);
    for _ in 0..n_del {
        deleted.insert(c.u32()? as usize);
    }
    let has_vec = c.take(1)?[0] != 0;
    let vectors = if has_vec {
        let width = if f16 { 2 } else { 4 };
        let raw = c.take(n.checked_mul(dim).context("overflow")? * width)?;
        let mut out = Vec::with_capacity((n - deleted.len().min(n)) * dim);
        for row in 0..n {
            if deleted.contains(&row) {
                continue;
            }
            let r = &raw[row * dim * width..(row + 1) * dim * width];
            if f16 {
                out.extend(
                    r.chunks_exact(2)
                        .map(|b| half::f16::from_le_bytes([b[0], b[1]]).to_f32()),
                );
            } else {
                out.extend(
                    r.chunks_exact(4)
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                );
            }
        }
        Some(out)
    } else {
        None
    };
    let ids = ids
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !deleted.contains(i))
        .map(|(_, s)| s)
        .collect();
    Ok(PartitionRows {
        pid,
        dim,
        ids,
        vectors,
    })
}

// ── Plan 4.30: attribute postings ─────────────────

pub const ATTR_DIR_MAGIC: &[u8; 8] = b"MVS_RRD1";
pub const ATTR_MAGIC: &[u8; 8] = b"MVS_RRA1";

/// One value of a field, as the directory names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrValue {
    pub value: String,
    /// Rows holding the value.
    pub total: u32,
    /// The value's region in the attribute object.
    pub region_off: u64,
    pub region_len: u64,
    /// Bytes of the region's cluster list (its first part).
    pub list_len: u32,
    /// xxh3-64 of the cluster list.
    pub list_xxh3: u64,
}

/// One (value, cluster) block in a region's cluster list. `block_off` is
/// relative to the region start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrBlockRef {
    pub cluster: u32,
    pub n: u32,
    pub block_off: u64,
    pub block_len: u32,
    pub xxh3: u64,
}

/// Encode a directory (sorted by value). Last 8 bytes: xxh3 of the rest.
pub fn encode_attr_dir(values: &[AttrValue]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(ATTR_DIR_MAGIC);
    put_u32(&mut out, values.len() as u32);
    for v in values {
        out.extend_from_slice(&(v.value.len() as u16).to_le_bytes());
        out.extend_from_slice(v.value.as_bytes());
        put_u32(&mut out, v.total);
        put_u64(&mut out, v.region_off);
        put_u64(&mut out, v.region_len);
        put_u32(&mut out, v.list_len);
        put_u64(&mut out, v.list_xxh3);
    }
    let d = xxh3_64(&out);
    put_u64(&mut out, d);
    out
}

pub fn decode_attr_dir(bytes: &[u8]) -> Result<Vec<AttrValue>> {
    ensure!(bytes.len() >= 20, "attribute directory too short");
    let (body, tail) = bytes.split_at(bytes.len() - 8);
    ensure!(
        u64::from_le_bytes(tail.try_into()?) == xxh3_64(body),
        "attribute directory digest mismatch"
    );
    let mut c = Cursor::new(body);
    ensure!(c.take(8)? == ATTR_DIR_MAGIC, "not an attribute directory");
    let n = c.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        let len = c.u16()? as usize;
        out.push(AttrValue {
            value: String::from_utf8(c.take(len)?.to_vec()).context("attribute value")?,
            total: c.u32()?,
            region_off: c.u64()?,
            region_len: c.u64()?,
            list_len: c.u32()?,
            list_xxh3: c.u64()?,
        });
    }
    Ok(out)
}

/// Encode a region's cluster list.
pub fn encode_attr_list(blocks: &[AttrBlockRef]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + blocks.len() * 28);
    put_u32(&mut out, blocks.len() as u32);
    for b in blocks {
        put_u32(&mut out, b.cluster);
        put_u32(&mut out, b.n);
        put_u64(&mut out, b.block_off);
        put_u32(&mut out, b.block_len);
        put_u64(&mut out, b.xxh3);
    }
    out
}

pub fn decode_attr_list(bytes: &[u8]) -> Result<Vec<AttrBlockRef>> {
    let mut c = Cursor::new(bytes);
    let n = c.u32()? as usize;
    ensure!(
        n.saturating_mul(28) + 4 <= bytes.len(),
        "cluster list declares {n} blocks"
    );
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(AttrBlockRef {
            cluster: c.u32()?,
            n: c.u32()?,
            block_off: c.u64()?,
            block_len: c.u32()?,
            xxh3: c.u64()?,
        });
    }
    Ok(out)
}

/// A (value, cluster) block: `n u32`, the matching rows' SQ4 rows, then
/// each row's index in the cluster's rerank section (u32).
pub fn encode_attr_block(sq_rows: &[u8], rows: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + sq_rows.len() + rows.len() * 4);
    put_u32(&mut out, rows.len() as u32);
    out.extend_from_slice(sq_rows);
    for &r in rows {
        put_u32(&mut out, r);
    }
    out
}

/// Decode a (value, cluster) block of `dim`-dimensional rows: the SQ4 rows
/// and the rerank row indexes.
pub fn decode_attr_block(bytes: &[u8], dim: usize) -> Result<(&[u8], Vec<u32>)> {
    let mut c = Cursor::new(bytes);
    let n = c.u32()? as usize;
    let sq = c.take(n.checked_mul(sq4_row_bytes(dim)).context("overflow")?)?;
    let mut rows = Vec::with_capacity(n);
    for _ in 0..n {
        rows.push(c.u32()?);
    }
    ensure!(
        c.pos() == bytes.len(),
        "trailing bytes in an attribute block"
    );
    Ok((sq, rows))
}

#[cfg(test)]
mod f16_row_tests {
    use super::*;

    #[test]
    fn f16_le_to_f32_matches_the_per_value_conversion() {
        let src: Vec<u8> = (0..=u16::MAX).flat_map(|h| h.to_le_bytes()).collect();
        for n in [0usize, 1, 7, 8, 9, 13, 768, 65_536] {
            let mut got = vec![0f32; n];
            f16_le_to_f32(&src[..2 * n], &mut got);
            for (i, g) in got.iter().enumerate() {
                let want = half::f16::from_le_bytes([src[2 * i], src[2 * i + 1]]).to_f32();
                assert_eq!(g.to_bits(), want.to_bits(), "value {i} of {n}");
            }
        }
    }

    #[test]
    fn f16_le_to_f32_reads_a_row_at_an_odd_offset() {
        // Rows start wherever the id of the row before them ended.
        let src: Vec<u8> = (0..768u16).flat_map(|h| h.to_le_bytes()).collect();
        let shifted: Vec<u8> = std::iter::once(0u8).chain(src.iter().copied()).collect();
        let mut got = vec![0f32; 768];
        f16_le_to_f32(&shifted[1..], &mut got);
        for (h, g) in (0..768u16).zip(&got) {
            assert_eq!(
                g.to_bits(),
                half::f16::from_bits(h).to_f32().to_bits(),
                "value {h}"
            );
        }
    }

    #[test]
    fn f16_le_to_f32_writes_no_more_than_both_slices_hold() {
        // A short source leaves the rest of the destination as it was, and a
        // short destination reads no further.
        let src: Vec<u8> = std::iter::repeat_n(0x3C00u16.to_le_bytes(), 20)
            .flatten()
            .collect();
        let mut got = vec![7f32; 24];
        f16_le_to_f32(&src, &mut got);
        assert!(got[..20].iter().all(|g| *g == 1.0) && got[20..].iter().all(|g| *g == 7.0));
        let mut short = vec![7f32; 11];
        f16_le_to_f32(&src, &mut short);
        assert!(short.iter().all(|g| *g == 1.0));
    }

    #[test]
    fn read_rerank_row_reads_the_vector_and_the_id() {
        let v: Vec<f32> = (0..13).map(|i| i as f32 * 0.5 - 3.0).collect();
        let mut row = Vec::new();
        put_rerank_row(&mut row, &v, "p-1", 5);
        let mut out = vec![0f32; 13];
        assert_eq!(read_rerank_row(&row, 13, &mut out).unwrap(), "p-1");
        assert_eq!(out, v);
    }
}
