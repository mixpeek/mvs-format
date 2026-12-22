//! Build one v2 generation from rows: cluster objects, the head, payload and id runs, keyword and numeric
//! postings, `meta.json`, and last the chain entry that makes it current (spec A.4.4).
//!
//! Rows are split into partitions of about `partition_rows` by k-means on a sample, and each partition becomes
//! one `MVS_RRC2` object of sub-clusters of about 400 rows, the layout the MVS compactor writes.

use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use rayon::prelude::*;
use xxhash_rust::xxh3::xxh3_64;

use crate::rangeread::format::METRIC_COSINE;
use crate::rangeread::tags::FieldTags;
use crate::store::Store;
use crate::v2::keys;
use crate::v2::segment::{
    cluster, head, postings, runs, ChainEntry, ClusterRows, CopiesRef, Counts, FieldMeta, GenerationMeta, IdRef, IdRow,
    ObjRef, PayloadKind, PayloadRow, Placed, PostingsKind, PostingsPart, PostingsRef, RowAddr, RunKind, RunRef,
    RunRow,
};
use crate::v2::setsum::WalSum;
use crate::v2::types::{BlockRef, NamespaceId, Position};

/// One document: its id, its vector and its payload (a JSON object).
pub struct Row {
    pub id: String,
    pub vector: Vec<f32>,
    pub payload: serde_json::Map<String, serde_json::Value>,
}

pub struct BuildOpts {
    /// The vector field's name.
    pub field: String,
    /// `rangeread::format::METRIC_*`.
    pub metric: u32,
    /// Rows a partition (one cluster object) aims for.
    pub partition_rows: usize,
    /// Payload fields posted for equality filters.
    pub keyword: Vec<String>,
    /// Payload fields posted for range filters.
    pub numeric: Vec<String>,
    /// The highest WAL commit these rows come from; 0 when they come from no WAL.
    pub frontier: u64,
    /// PUTs in flight.
    pub concurrency: usize,
    /// The code sections: `rabitq1` sign codes or `rabitq1pr` residual codes.
    pub codes: crate::rangeread::build::Codes,
    /// How rows become sub-clusters: k-means within each partition (the compactor's way), or k-means over every
    /// row with the sub-clusters then grouped into partitions.
    pub global: bool,
    /// k-means update rounds for the global layout.
    pub iters: usize,
    /// Keyword values holding at most this share of the rows get code copies.
    pub copy_share: f64,
    /// The writer id in the generation id (`g-<frontier>-<uid>`), which every key of the generation carries.
    /// `None` takes this process's id. A build split across processes ([`plan`], [`encode_partition`],
    /// [`finish`]) names one, and so does a build whose bytes must be reproducible.
    pub writer_uid: Option<u32>,
    /// Multi-vector fields (spec B.10): field name to each row's tokens, by id. Each field is written as one
    /// `MVS_MVF1` object, which makes `meta.json` format 3. An id here must be a row's id.
    pub multi: BTreeMap<String, BTreeMap<String, Vec<Vec<f32>>>>,
}

impl Default for BuildOpts {
    fn default() -> Self {
        BuildOpts {
            field: "e".into(),
            metric: METRIC_COSINE,
            partition_rows: 2_048,
            keyword: Vec::new(),
            numeric: Vec::new(),
            frontier: 0,
            concurrency: 32,
            codes: crate::rangeread::CODES,
            global: true,
            iters: 20,
            copy_share: 0.125,
            writer_uid: None,
            multi: BTreeMap::new(),
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct Built {
    pub gen_id: String,
    pub seq: u64,
    pub rows: usize,
    pub partitions: usize,
    pub clusters: usize,
    pub objects: usize,
    pub bytes: u64,
}

/// Rows per training sample for the partition centroids.
const SAMPLE_PER_PARTITION: usize = 64;

/// Assign each row to its nearest partition centroid, after training the centroids on a sample.
fn partition(vectors: &[f32], dim: usize, parts: usize, cosine: bool) -> Vec<Vec<usize>> {
    let n = vectors.len() / dim;
    if parts <= 1 {
        return vec![(0..n).collect()];
    }
    let want = (parts * SAMPLE_PER_PARTITION).min(n);
    let stride = n as f64 / want as f64;
    let mut sample = Vec::with_capacity(want * dim);
    for i in 0..want {
        let r = (i as f64 * stride) as usize;
        sample.extend_from_slice(&vectors[r * dim..(r + 1) * dim]);
    }
    let (cents, _) = crate::rangeread::build::kmeans(&sample, dim, parts, cosine, 0);
    let assign: Vec<usize> = (0..n)
        .into_par_iter()
        .map(|i| {
            let v = &vectors[i * dim..(i + 1) * dim];
            let mut best = (0, f32::NEG_INFINITY);
            for (j, c) in cents.iter().enumerate() {
                let s = if cosine {
                    crate::index::simd::dot_product(v, c)
                } else {
                    -v.iter().zip(c).map(|(a, b)| (a - b) * (a - b)).sum::<f32>()
                };
                if s > best.1 {
                    best = (j, s);
                }
            }
            best.0
        })
        .collect();
    let mut out = vec![Vec::new(); cents.len()];
    for (i, p) in assign.into_iter().enumerate() {
        out[p].push(i);
    }
    out.retain(|p| !p.is_empty());
    out
}

/// Rows a sub-cluster aims for, and training rows per sub-cluster for the global layout.
const SUB_TARGET: usize = crate::rangeread::build::RR_CLUSTER_TARGET;
const SAMPLE_PER_SUB: usize = 128;

/// Sub-clusters by k-means over a sample of every row, every row assigned to its nearest, then the sub-clusters
/// grouped into partitions of about `partition_rows` by k-means over their centroids. One object per partition.
fn global_layout(
    rows: &[Row],
    vectors: &[f32],
    dim: usize,
    opts: &BuildOpts,
) -> Result<Vec<(u32, crate::rangeread::build::BuiltObject)>> {
    use crate::rangeread::build::{build_object_from, kmeans_iters};
    let cosine = opts.metric == METRIC_COSINE;
    let n = rows.len();
    let ks = n.div_ceil(SUB_TARGET).max(1);
    let want = (ks * SAMPLE_PER_SUB).min(n);
    let stride = n as f64 / want as f64;
    let mut sample = Vec::with_capacity(want * dim);
    for i in 0..want {
        let r = (i as f64 * stride) as usize;
        sample.extend_from_slice(&vectors[r * dim..(r + 1) * dim]);
    }
    let (cents, _) = kmeans_iters(&sample, dim, ks, cosine, 0, opts.iters);
    drop(sample);
    let assign = crate::rangeread::build::assign_nearest(vectors, dim, &cents, cosine);
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); cents.len()];
    for (i, &a) in assign.iter().enumerate() {
        members[a].push(i);
    }
    // Group the non-empty sub-clusters into partitions.
    let live: Vec<usize> = (0..cents.len()).filter(|&c| !members[c].is_empty()).collect();
    let parts = n.div_ceil(opts.partition_rows.max(1)).min(live.len()).max(1);
    let flat: Vec<f32> = live.iter().flat_map(|&c| cents[c].iter().copied()).collect();
    let (_, group) = kmeans_iters(&flat, dim, parts, cosine, 0, opts.iters);
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (j, &g) in group.iter().enumerate() {
        groups.entry(g).or_default().push(live[j]);
    }
    let groups: Vec<Vec<usize>> = groups.into_values().collect();
    groups
        .par_iter()
        .enumerate()
        .map(|(pid, subs)| {
            let (mut ids, mut v, mut local, mut lc) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for (j, &c) in subs.iter().enumerate() {
                lc.push(cents[c].clone());
                for &i in &members[c] {
                    ensure!(rows[i].id.len() <= u16::MAX as usize, "id {} is over 65,535 bytes", rows[i].id);
                    ids.push(rows[i].id.clone());
                    v.extend_from_slice(&vectors[i * dim..(i + 1) * dim]);
                    local.push(j);
                }
            }
            ensure!(v.iter().all(|x| x.is_finite()), "partition {pid} holds a non-finite component");
            ensure!(lc.len() <= u16::MAX as usize, "partition {pid} has {} sub-clusters", lc.len());
            Ok((pid as u32, build_object_from(pid as u32, dim, &ids, &v, &lc, &local, opts.codes)))
        })
        .collect()
}

/// One sub-cluster's code section, decoded: per row its code bytes, its scale (`rabitq1pr` only) and its squared
/// norm.
struct Rows {
    bpv: usize,
    bits: Vec<u8>,
    scale: Vec<f32>,
    norms: Vec<f32>,
    /// `rq4` sections, decoded whole (the fields above are empty then).
    rq4: Option<crate::rangeread::rq4::Rq4Section>,
}

fn decode_sections(code_secs: &[Vec<u8>], dim: usize, codes: crate::rangeread::build::Codes) -> Result<Vec<Rows>> {
    use crate::rangeread::build::Codes;
    use crate::rangeread::packed::{PackedRotation, PackedSection};
    let bpv = match codes {
        Codes::PackedResidual => PackedRotation::new(dim)?.code_bytes(),
        Codes::Padded => dim.next_power_of_two().max(8) / 8,
        Codes::Rq4 => 0,
    };
    code_secs
        .iter()
        .map(|b| {
            Ok(match codes {
                Codes::Rq4 => Rows {
                    bpv,
                    bits: Vec::new(),
                    scale: Vec::new(),
                    norms: Vec::new(),
                    rq4: Some(crate::rangeread::rq4::Rq4Section::decode(b, dim)?),
                },
                Codes::Padded => {
                    let (s, _) = crate::rangeread::format::decode_code_section(b, bpv)?;
                    Rows { bpv, bits: s.bits, scale: Vec::new(), norms: s.norms_sq, rq4: None }
                }
                Codes::PackedResidual => {
                    let s = PackedSection::decode(b, bpv)?;
                    Rows { bpv, bits: s.bits, scale: s.scale, norms: s.norms_sq, rq4: None }
                }
            })
        })
        .collect()
}

/// A code section in the field's layout holding the rows `ords` (ordinals), in that order.
fn section_of(rows: &[Rows], ords: &[u64], packed: bool) -> Vec<u8> {
    if rows.first().is_some_and(|r| r.rq4.is_some()) {
        let mut out = crate::rangeread::rq4::Rq4Section { n: 0, lo: vec![], delta: vec![], norms_sq: vec![], levels: vec![] };
        for o in ords {
            let (c, r) = ((o >> 32) as usize, (*o as u32) as usize);
            out.extend(&rows[c].rq4.as_ref().expect("every section is rq4").select(&[r]));
        }
        return out.encode();
    }
    let (mut bits, mut scale, mut norms) = (Vec::new(), Vec::new(), Vec::new());
    for o in ords {
        let (c, r) = ((o >> 32) as usize, (*o as u32) as usize);
        let s = &rows[c];
        bits.extend_from_slice(&s.bits[r * s.bpv..(r + 1) * s.bpv]);
        if packed {
            scale.push(s.scale[r]);
        }
        norms.push(s.norms[r]);
    }
    if packed {
        crate::rangeread::packed::PackedSection { n: ords.len(), bits, scale, norms_sq: norms }.encode()
    } else {
        crate::rangeread::format::encode_code_section(&bits, &norms)
    }
}

/// The code copies of the values of `values` holding at most `copy_share` of the `n` rows: the directory and the
/// body (see [`CopiesRef`]), and how many values and rows they hold. `None` when no value qualifies.
fn copy_codes(
    values: &BTreeMap<String, Vec<(u32, u32)>>,
    rows: &[Rows],
    opts: &BuildOpts,
    n: usize,
) -> Result<Option<(Vec<u8>, Vec<u8>, u64, u64)>> {
    use crate::rangeread::format::{encode_attr_dir, AttrValue};
    let packed = opts.codes == crate::rangeread::build::Codes::PackedResidual;
    let cap = ((n as f64 * opts.copy_share) as usize).max(1);
    let mut body = Vec::new();
    let mut dir = Vec::new();
    let mut rows_total = 0u64;
    for (value, set) in values {
        let mut ords: Vec<u64> = set.iter().map(|&(c, r)| postings::ordinal(c, r)).collect();
        ords.sort_unstable();
        ords.dedup();
        if ords.is_empty() || ords.len() > cap {
            continue;
        }
        let off = body.len();
        body.extend_from_slice(&(ords.len() as u32).to_le_bytes());
        for o in &ords {
            body.extend_from_slice(&o.to_le_bytes());
        }
        body.extend_from_slice(&section_of(rows, &ords, packed));
        let len = body.len() - off;
        let d = xxh3_64(&body[off..]);
        dir.push(AttrValue {
            value: value.clone(),
            total: ords.len() as u32,
            region_off: off as u64,
            region_len: len as u64,
            list_len: len as u32,
            list_xxh3: d,
        });
        rows_total += ords.len() as u64;
    }
    if dir.is_empty() {
        return Ok(None);
    }
    let values_n = dir.len() as u64;
    Ok(Some((encode_attr_dir(&dir), body, values_n, rows_total)))
}

/// The code column of numeric postings: per page of the `MVS_RRN1` object `num`, a code section of that page's
/// rows in the page's order. Its directory is `u32 pages`, then per page `u64 off, u32 len, u64 xxh3`, then the
/// xxh3 of everything before it. The directory, the body, and the rows held.
fn code_column(num: &[u8], footer: &[u8], rows: &[Rows], packed: bool) -> Result<(Vec<u8>, Vec<u8>, u64)> {
    let foot = postings::decode_numeric_footer(footer)?;
    let mut body = Vec::new();
    let mut dir = Vec::new();
    dir.extend_from_slice(&(foot.pages.len() as u32).to_le_bytes());
    let mut total = 0u64;
    for p in &foot.pages {
        let entries = postings::decode_numeric_page(&num[p.off as usize..p.off as usize + p.len as usize])?;
        let ords: Vec<u64> = entries.iter().map(|&(_, c, r)| postings::ordinal(c, r)).collect();
        let off = body.len();
        body.extend_from_slice(&section_of(rows, &ords, packed));
        dir.extend_from_slice(&(off as u64).to_le_bytes());
        dir.extend_from_slice(&((body.len() - off) as u32).to_le_bytes());
        dir.extend_from_slice(&xxh3_64(&body[off..]).to_le_bytes());
        total += ords.len() as u64;
    }
    let d = xxh3_64(&dir);
    dir.extend_from_slice(&d.to_le_bytes());
    Ok((dir, body, total))
}

fn obj(key: String, bytes: &[u8]) -> ObjRef {
    ObjRef { key, size: bytes.len() as u64, xxh3: xxh3_64(bytes) }
}

/// The JSON number at `path` in `payload`, dots separating members.
fn number_at(payload: &serde_json::Map<String, serde_json::Value>, path: &str) -> Option<f64> {
    value_at(payload, path)?.as_f64()
}

pub(crate) fn value_at<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Option<&'a serde_json::Value> {
    let mut parts = path.split('.');
    let mut v = payload.get(parts.next()?)?;
    for p in parts {
        v = v.as_object()?.get(p)?;
    }
    Some(v)
}

/// Build a generation of namespace `ns` from `rows` and make it current. The namespace must have no generation.
pub fn build(store: &Store, ns: &str, rows: Vec<Row>, opts: &BuildOpts) -> Result<Built> {
    let nsid = NamespaceId::new(ns.to_string()).map_err(|e| anyhow::anyhow!("{e}"))?;
    ensure!(!rows.is_empty(), "no rows to build");
    let dim = rows[0].vector.len();
    ensure!(dim > 0, "vectors of dimension 0");
    ensure!(
        opts.codes == crate::rangeread::build::Codes::Padded || crate::rangeread::packed::usable(dim),
        "rabitq1pr and rq4 codes need a dimension that is a multiple of 64, not {dim}"
    );
    for r in &rows {
        ensure!(r.vector.len() == dim, "{} has {} dimensions, the first row {dim}", r.id, r.vector.len());
    }
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    for r in &rows {
        ensure!(seen.insert(r.id.as_str()), "id {} given twice", r.id);
    }
    drop(seen);
    let existing = store.list(&keys::chain_prefix(&nsid))?;
    ensure!(existing.is_empty(), "namespace {ns} already has a generation; append to it instead");
    // The namespace's record (A.3.5), so a reader finds a namespace whose only history is this generation.
    let record = serde_json::to_vec(&crate::v2::types::ExistsRecord::new("mvs-index"))?;
    if let Err(e) = store.put_if_absent(&keys::exists_record(&nsid), record) {
        ensure!(e.to_string().contains("exists"), "{e:#}");
    }

    let built = encode_all(&rows, dim, opts)?;
    finish_built(store, &nsid, rows, dim, built, opts)
}

/// The rows of each partition of the compactor's layout (`BuildOpts::global` false): row indexes into
/// `vectors`, partition `p` at index `p`. Centroids are trained on a sample and every row goes to its nearest,
/// so the answer depends on the vectors and `partition_rows` alone.
pub fn plan(vectors: &[f32], dim: usize, opts: &BuildOpts) -> Vec<Vec<usize>> {
    let n = vectors.len() / dim.max(1);
    let parts = n.div_ceil(opts.partition_rows.max(1));
    partition(vectors, dim, parts, opts.metric == METRIC_COSINE)
}

/// One partition's cluster object: its sub-clusters, codes, SQ4 rows and rerank rows. A pure function of the
/// partition's number, ids and vectors (the sub-cluster k-means is seeded by `pid`), so any process may run it.
pub fn encode_partition(
    pid: u32,
    dim: usize,
    ids: Vec<String>,
    vectors: Vec<f32>,
    opts: &BuildOpts,
) -> Result<crate::rangeread::build::BuiltObject> {
    cluster::encode_with(pid, &ClusterRows { dim, metric: opts.metric, ids, vectors }, opts.codes)
}

/// A cluster object as a worker hands it to [`finish`]: `<pid>.blk` holds the object's bytes, `<pid>.meta` what
/// the head and the id run need of it (each sub-cluster's place, centroid and ids), with the bytes' length and
/// xxh3 so a truncated or swapped file is refused.
#[derive(serde::Serialize, serde::Deserialize)]
struct Staged {
    pid: u32,
    len: u64,
    xxh3: u64,
    /// Per sub-cluster, `ClusterRef`'s fields in declaration order.
    clusters: Vec<(u32, u64, u32, u64, u32, u64, u32, u64, u32, u32, u64)>,
    centroids: Vec<Vec<f32>>,
    ids: Vec<Vec<String>>,
}

/// Write partition `pid`'s object under `dir` for [`stage_read`].
pub fn stage_write(dir: &std::path::Path, pid: u32, b: &crate::rangeread::build::BuiltObject) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let meta = Staged {
        pid,
        len: b.bytes.len() as u64,
        xxh3: xxh3_64(&b.bytes),
        clusters: b
            .clusters
            .iter()
            .map(|c| {
                (c.object, c.code_off, c.code_len, c.ids_off, c.ids_len, c.sq_off, c.sq_len, c.rerank_off, c.row_bytes, c.n, c.code_xxh3)
            })
            .collect(),
        centroids: b.centroids.clone(),
        ids: b.ids.clone(),
    };
    std::fs::write(dir.join(format!("{pid:06}.blk")), &b.bytes)?;
    // The meta last: a partition whose meta exists has its whole object.
    std::fs::write(dir.join(format!("{pid:06}.meta")), rmp_serde::to_vec(&meta)?)?;
    Ok(())
}

/// Every staged object under `dir`, by partition number, each checked against its recorded length and xxh3.
pub fn stage_read(dir: &std::path::Path) -> Result<Vec<(u32, crate::rangeread::build::BuiltObject)>> {
    let mut names: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "meta"))
        .collect();
    names.sort();
    names
        .par_iter()
        .map(|m| {
            let meta: Staged = rmp_serde::from_slice(&std::fs::read(m)?)?;
            let bytes = std::fs::read(m.with_extension("blk"))?;
            ensure!(
                bytes.len() as u64 == meta.len && xxh3_64(&bytes) == meta.xxh3,
                "{}: the object is not the one its meta records",
                m.display()
            );
            let clusters = meta
                .clusters
                .into_iter()
                .map(|c| crate::rangeread::format::ClusterRef {
                    object: c.0,
                    code_off: c.1,
                    code_len: c.2,
                    ids_off: c.3,
                    ids_len: c.4,
                    sq_off: c.5,
                    sq_len: c.6,
                    rerank_off: c.7,
                    row_bytes: c.8,
                    n: c.9,
                    code_xxh3: c.10,
                })
                .collect();
            // `sq` is the SQ4 sections again, which the object's bytes already hold and `finish` does not read.
            Ok((meta.pid, crate::rangeread::build::BuiltObject { bytes, clusters, centroids: meta.centroids, sq: Vec::new(), ids: meta.ids }))
        })
        .collect()
}

/// Every partition's cluster object, in this process: the global layout, or [`plan`] then
/// [`encode_partition`] for each partition in parallel.
fn encode_all(rows: &[Row], dim: usize, opts: &BuildOpts) -> Result<Vec<(u32, crate::rangeread::build::BuiltObject)>> {
    let n = rows.len();
    let mut vectors: Vec<f32> = Vec::with_capacity(n * dim);
    for r in rows {
        vectors.extend_from_slice(&r.vector);
    }
    if opts.global {
        return global_layout(rows, &vectors, dim, opts);
    }
    plan(&vectors, dim, opts)
        .par_iter()
        .enumerate()
        .map(|(pid, members)| {
            let mut v = Vec::with_capacity(members.len() * dim);
            for &i in members {
                v.extend_from_slice(&vectors[i * dim..(i + 1) * dim]);
            }
            let ids = members.iter().map(|&i| rows[i].id.clone()).collect();
            encode_partition(pid as u32, dim, ids, v, opts).map(|b| (pid as u32, b))
        })
        .collect()
}

/// Make a generation of namespace `ns` current from cluster objects built elsewhere ([`encode_partition`], read
/// back with [`stage_read`]): `rows` are every row's id and payload (their vectors are not read), `built` the
/// objects by partition number. The namespace must have no generation. With one `BuildOpts::writer_uid`, the
/// bytes are those [`build`] writes for the same rows.
pub fn finish(
    store: &Store,
    ns: &str,
    rows: Vec<Row>,
    dim: usize,
    mut built: Vec<(u32, crate::rangeread::build::BuiltObject)>,
    opts: &BuildOpts,
) -> Result<Built> {
    let nsid = NamespaceId::new(ns.to_string()).map_err(|e| anyhow::anyhow!("{e}"))?;
    ensure!(!rows.is_empty(), "no rows to build");
    ensure!(dim > 0, "vectors of dimension 0");
    built.sort_by_key(|(pid, _)| *pid);
    for (i, (pid, _)) in built.iter().enumerate() {
        ensure!(*pid as usize == i, "partition {i} is missing from the staged objects (found {pid})");
    }
    let staged: usize = built.iter().flat_map(|(_, b)| b.ids.iter()).map(Vec::len).sum();
    ensure!(staged == rows.len(), "the staged objects hold {staged} rows, the payloads {}", rows.len());
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    for r in &rows {
        ensure!(seen.insert(r.id.as_str()), "id {} given twice", r.id);
    }
    for (pid, b) in &built {
        for id in b.ids.iter().flatten() {
            ensure!(seen.contains(id.as_str()), "partition {pid} holds id {id}, which no payload row has");
        }
    }
    drop(seen);
    let existing = store.list(&keys::chain_prefix(&nsid))?;
    ensure!(existing.is_empty(), "namespace {ns} already has a generation; append to it instead");
    let record = serde_json::to_vec(&crate::v2::types::ExistsRecord::new("mvs-index"))?;
    if let Err(e) = store.put_if_absent(&keys::exists_record(&nsid), record) {
        ensure!(e.to_string().contains("exists"), "{e:#}");
    }
    finish_built(store, &nsid, rows, dim, built, opts)
}

fn finish_built(
    store: &Store,
    nsid: &NamespaceId,
    rows: Vec<Row>,
    dim: usize,
    built: Vec<(u32, crate::rangeread::build::BuiltObject)>,
    opts: &BuildOpts,
) -> Result<Built> {
    let nsid = nsid.clone();
    let frontier = Position(opts.frontier);
    let gen = keys::gen_id(frontier, opts.writer_uid.unwrap_or_else(std::process::id));
    let n = rows.len();

    let mut puts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut blobs: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut placed = Vec::with_capacity(built.len());
    // Where each id lives: (partition, sub-cluster, row), and its head ordinal.
    let mut addr: std::collections::HashMap<String, RowAddr> = std::collections::HashMap::with_capacity(n);
    let mut ordinal_of: BTreeMap<(u32, u16), u32> = BTreeMap::new();
    let mut next_ordinal = 0u32;
    // Each sub-cluster's code section, by head ordinal: what the keyword code copies are cut from.
    let mut code_secs: Vec<Vec<u8>> = Vec::new();
    for (pid, b) in built {
        let o = obj(keys::cluster_key(&nsid, &opts.field, pid, &gen), &b.bytes);
        blobs.insert(o.key.clone(), (o.size, o.xxh3));
        for (s, ids) in b.ids.iter().enumerate() {
            let cl = &b.clusters[s];
            code_secs.push(b.bytes[cl.code_off as usize..cl.code_off as usize + cl.code_len as usize].to_vec());
            ordinal_of.insert((pid, s as u16), next_ordinal);
            next_ordinal += 1;
            for (r, id) in ids.iter().enumerate() {
                addr.insert(id.clone(), RowAddr { pid, sub: s as u16, row: r as u32 });
            }
        }
        placed.push(Placed { pid, obj: o.clone(), clusters: b.clusters, centroids: b.centroids });
        puts.push((o.key, b.bytes));
    }
    let n_clusters = next_ordinal as usize;
    let head_ord = |a: &RowAddr| -> (u32, u32) { (ordinal_of[&(a.pid, a.sub)], a.row) };

    // Payload and id runs: one run each, rows in id order.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| rows[a].id.cmp(&rows[b].id));
    let seq = opts.frontier.max(1);
    let mut run_refs = Vec::new();
    for kind in [RunKind::Payload, RunKind::Ids] {
        let mut enc = runs::RunEncoder::new(kind, 0);
        for &i in &order {
            let r = &rows[i];
            let row = match kind {
                RunKind::Payload => RunRow::Payload(PayloadRow {
                    id: r.id.clone(),
                    seq,
                    kind: PayloadKind::Row,
                    json: serde_json::to_vec(&r.payload)?,
                }),
                RunKind::Ids => RunRow::Id(IdRow {
                    id: r.id.clone(),
                    seq,
                    live: true,
                    refs: vec![IdRef { field: 0, addr: addr[&r.id] }],
                }),
            };
            enc.push(&row)?;
        }
        let run = enc.finish(frontier.0)?;
        let key = keys::run_key(&nsid, kind, 0, &gen, 0);
        let o = obj(key.clone(), &run.bytes);
        blobs.insert(key.clone(), (o.size, o.xxh3));
        run_refs.push(RunRef {
            kind,
            level: 0,
            frontier,
            obj: o,
            footer: BlockRef { key: key.clone(), off: run.footer_off, len: run.footer_len, xxh3: run.footer_xxh3 },
            pages: run.pages,
            rows: run.rows,
            first_id: run.first_id,
            last_id: run.last_id,
        });
        puts.push((key, run.bytes));
    }
    let id_runs = vec![run_refs.pop().context("id run")?];
    let payload_runs = vec![run_refs.pop().context("payload run")?];

    // Postings under the vector field, addressed by head ordinal.
    let decoded = if opts.keyword.is_empty() && opts.numeric.is_empty() {
        Vec::new()
    } else {
        decode_sections(&code_secs, dim, opts.codes)?
    };
    drop(code_secs);
    let mut posted: BTreeMap<String, PostingsRef> = BTreeMap::new();
    for f in &opts.keyword {
        let mut values: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
        for r in &rows {
            let v = match value_at(&r.payload, f) {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Bool(b)) => b.to_string(),
                Some(serde_json::Value::Number(x)) => x.to_string(),
                _ => continue,
            };
            values.entry(v).or_default().push(head_ord(&addr[&r.id]));
        }
        let copies = copy_codes(&values, &decoded, opts, n)?;
        let e = postings::encode_keyword(&values)?;
        let dir = obj(keys::attr_dir_key(&nsid, &gen, &opts.field, f), &e.dir);
        let body_key = keys::attr_body_key(&nsid, &gen, &opts.field, f);
        let body = obj(body_key.clone(), &e.body);
        blobs.insert(body_key.clone(), (body.size, body.xxh3));
        let part = PostingsPart {
            kind: PostingsKind::Keyword,
            dir: Some(dir.clone()),
            body,
            footer: Some(BlockRef { key: body_key.clone(), off: e.footer_off, len: e.footer_len, xxh3: e.footer_xxh3 }),
            values: e.values as u64,
            census: None,
            opaque: Vec::new(),
            complete: None,
            copies: copies.map(|(qdir, qbody, values, rows)| {
                let d = obj(keys::copies_dir_key(&nsid, &gen, &opts.field, f), &qdir);
                let b = obj(keys::copies_body_key(&nsid, &gen, &opts.field, f), &qbody);
                blobs.insert(b.key.clone(), (b.size, b.xxh3));
                puts.push((d.key.clone(), qdir));
                puts.push((b.key.clone(), qbody));
                CopiesRef { dir: d, body: b, values, rows }
            }),
        };
        posted.entry(f.clone()).or_default().parts.insert(opts.field.clone(), part);
        puts.push((dir.key, e.dir));
        puts.push((body_key, e.body));
    }
    for f in &opts.numeric {
        let entries: Vec<(f64, u32, u32)> = rows
            .iter()
            .filter_map(|r| {
                let v = number_at(&r.payload, f)?;
                let (c, row) = head_ord(&addr[&r.id]);
                Some((v, c, row))
            })
            .collect();
        let e = postings::encode_numeric(entries, n_clusters)?;
        let key = keys::num_key(&nsid, &gen, &opts.field, f);
        let body = obj(key.clone(), &e.bytes);
        blobs.insert(key.clone(), (body.size, body.xxh3));
        let part = PostingsPart {
            kind: PostingsKind::Numeric,
            dir: None,
            body,
            footer: Some(BlockRef { key: key.clone(), off: e.footer_off, len: e.footer_len, xxh3: e.footer_xxh3 }),
            values: e.entries,
            census: None,
            opaque: Vec::new(),
            complete: None,
            copies: None,
        };
        // The footer again under a key the generation id names, so a reader gets it beside meta.json, and the
        // code column, so a narrow range scores its rows from the pages it reads.
        let foot = e.bytes[e.footer_off as usize..e.footer_off as usize + e.footer_len as usize].to_vec();
        let packed = opts.codes == crate::rangeread::build::Codes::PackedResidual;
        let (qdir, qbody, qrows) = code_column(&e.bytes, &foot, &decoded, packed)?;
        let d = obj(keys::copies_dir_key(&nsid, &gen, &opts.field, f), &qdir);
        let b = obj(keys::copies_body_key(&nsid, &gen, &opts.field, f), &qbody);
        blobs.insert(b.key.clone(), (b.size, b.xxh3));
        let pages = (qdir.len() as u64 - 12) / 20;
        let mut part = part;
        part.copies = Some(CopiesRef { dir: d.clone(), body: b.clone(), values: pages, rows: qrows });
        puts.push((d.key, qdir));
        puts.push((b.key, qbody));
        posted.entry(f.clone()).or_default().parts.insert(opts.field.clone(), part);
        puts.push((keys::num_footer_key(&nsid, &gen, &opts.field, f), foot));
        puts.push((key, e.bytes));
    }

    // The head.
    ensure!(
        opts.codes == crate::rangeread::build::Codes::Padded || crate::rangeread::packed::usable(dim),
        "rabitq1pr and rq4 codes need a dimension that is a multiple of 64"
    );
    let mut tags = FieldTags::current_for(dim);
    tags.insert("codes", opts.codes.tag());
    let placed_refs: Vec<&Placed> = placed.iter().collect();
    let h = head::assemble(dim as u32, opts.metric, frontier.0, tags.clone(), &placed_refs);
    let fine_key = keys::fine_key(&nsid, &gen, &opts.field);
    let (hb, fine) = head::encode(&h, &fine_key, head::TWO_LEVEL_ABOVE);
    let fine_obj = fine.map(|f| {
        tags.insert("centroids", "i8");
        tags.insert("head", "two_level");
        let o = obj(fine_key.clone(), &f);
        puts.push((fine_key.clone(), f));
        o
    });
    let head_obj = obj(keys::head_key(&nsid, &gen, &opts.field), &hb);
    puts.push((head_obj.key.clone(), hb));
    let mut fields = BTreeMap::new();
    fields.insert(
        opts.field.clone(),
        FieldMeta {
            ordinal: 0,
            dim: dim as u32,
            metric: opts.metric,
            tags,
            head: head_obj,
            fine: fine_obj,
            objects: h.objects.len() as u32,
            clusters: h.clusters.len() as u32,
            rows: n as u64,
            code_budget: None,
            deltas: BTreeMap::new(),
        },
    );
    let mut per_field = BTreeMap::new();
    per_field.insert(opts.field.clone(), n as u64);
    let mut multi = BTreeMap::new();
    if !opts.multi.is_empty() {
        let ids: std::collections::HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        for (name, docs) in &opts.multi {
            ensure!(!fields.contains_key(name), "{name} is both a dense and a multi-vector field");
            let enc = docs
                .iter()
                .map(|(id, t)| {
                    ensure!(ids.contains(id.as_str()), "multi-vector field {name}: {id} is not a row");
                    crate::v2::segment::multi::DocRows::encode(id, t)
                })
                .collect::<Result<Vec<_>>>()?;
            if enc.is_empty() {
                continue;
            }
            let (bytes, sections) = crate::v2::segment::multi::encode(&enc)?;
            let o = obj(keys::multi_key(&nsid, name, &gen), &bytes);
            blobs.insert(o.key.clone(), (o.size, o.xxh3));
            multi.insert(name.clone(), crate::v2::segment::MultiRef::new(o.clone(), &sections));
            puts.push((o.key, bytes));
        }
    }
    let wal = WalSum::default();
    let meta = GenerationMeta {
        format: GenerationMeta::format_with(&[], &multi),
        namespace: nsid.clone(),
        gen_id: gen.clone(),
        frontier,
        prev: None,
        fields,
        payload_runs,
        id_runs,
        postings: posted,
        bm25: BTreeMap::new(),
        bm25_declared: BTreeMap::new(),
        multi,
        blobs: blobs.iter().map(|(k, &(s, d))| (k.clone(), s, d)).collect(),
        counts: Counts { rows: n as u64, per_field },
        wal_setsum: wal.hex(),
        wal_ops: wal.ops,
        ancestors: Vec::new(),
        postings_config: None,
    };
    let meta_bytes = meta.encode()?;
    let meta_obj = obj(keys::meta_key(&nsid, &gen), &meta_bytes);
    puts.push((meta_obj.key.clone(), meta_bytes));

    let bytes: u64 = puts.iter().map(|(_, b)| b.len() as u64).sum();
    let objects = puts.len() + 1;
    store.put_many(puts, opts.concurrency)?;

    // The commit point.
    let entry = ChainEntry {
        seq: 1,
        gen_id: gen.clone(),
        frontier,
        prev: None,
        meta: meta_obj,
        wal_setsum: wal.hex(),
        wal_ops: wal.ops,
    };
    let eb = entry.encode()?;
    let total = bytes + eb.len() as u64;
    store.put(&keys::chain_key(&nsid, 1), eb)?;
    Ok(Built {
        gen_id: gen.0,
        seq: 1,
        rows: n,
        partitions: placed.len(),
        clusters: n_clusters,
        objects,
        bytes: total,
    })
}
