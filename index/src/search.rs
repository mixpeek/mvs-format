//! Answer one dense query from object storage with nothing cached, by the path of spec B.9.
//!
//! Waves, each a set of concurrent ranged GETs:
//!
//! 1. LIST the chain; its first name is the newest generation (A2 orders names newest first).
//! 2. the chain entry;
//! 3. `meta.json`;
//! 4. the head, with the filter's postings directory or numeric footer beside it;
//! 5. a filtered query: the row set (keyword) or the numeric pages that can hold matches;
//! 6. the code sections of the probed clusters (skipped when the filter leaves at most 2,048 rows);
//! 7. the rerank rows of the best candidates, adjacent rows merged into one range;
//! 8. with `hydrate`: the payload pages of the hits, their page table read in wave 4.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{bail, ensure, Context, Result};

use crate::index::rabitq::{RaBitQCodebook, RaBitQCodes};
use crate::rangeread::build::Codes;
use crate::rangeread::format::{self, Head, METRIC_COSINE, METRIC_IP};
use crate::rangeread::packed::{PackedRotation, PackedSection};
use crate::store::{Range, Reads, Store};
use crate::v2::keys;
use crate::v2::segment::{postings, runs, ChainEntry, GenerationMeta, PostingsKind, RunKind, RunRow};
use crate::v2::types::NamespaceId;

/// A filter one postings part answers.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Filter {
    Eq { field: String, value: String },
    Range { field: String, gte: Option<f64>, lt: Option<f64> },
}

impl Filter {
    /// Whether a row with `payload` passes, judged as the postings judge it.
    pub fn admits(&self, payload: &serde_json::Map<String, serde_json::Value>) -> bool {
        match self {
            Filter::Eq { field, value } => match crate::gen::value_at(payload, field) {
                Some(serde_json::Value::String(s)) => s == value,
                Some(serde_json::Value::Bool(b)) => &b.to_string() == value,
                Some(serde_json::Value::Number(x)) => &x.to_string() == value,
                _ => false,
            },
            Filter::Range { field, gte, lt } => crate::gen::value_at(payload, field)
                .and_then(|v| v.as_f64())
                .is_some_and(|x| gte.is_none_or(|g| x >= g) && lt.is_none_or(|l| x < l)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub k: usize,
    /// Code-section bytes to probe; 0 takes the field's default.
    pub budget: u64,
    /// Candidates reranked from their f16 rows.
    pub rerank: usize,
    /// Return each hit's payload.
    pub hydrate: bool,
    /// Ranges of one object at most this many bytes apart are read in one GET.
    pub gap: u64,
    /// Rerank rows at most this many rows apart are read in one GET.
    pub rerank_gap: u64,
}

impl Default for Params {
    fn default() -> Self {
        Params { k: 10, budget: 0, rerank: 512, hydrate: false, gap: 0, rerank_gap: COALESCE_GAP_ROWS }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Hit {
    pub id: String,
    pub score: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

#[derive(Debug, serde::Serialize)]
pub struct Answer {
    pub hits: Vec<Hit>,
    pub reads: Reads,
    /// Rows the filter kept, when there was one.
    pub matched: Option<usize>,
    pub probed_clusters: usize,
    pub candidates: usize,
}

/// Filtered sets at most this size may be reranked exactly, with no code sections (B.9.3).
const EXACT_ROWS: usize = 2_048;
/// A masked probe continues until its clusters hold this many rows of the set per k.
const MASK_COVER_PER_K: usize = 16;
/// Rerank rows at most this many strides apart share one range.
const COALESCE_GAP_ROWS: u64 = 32;
/// The longest merged range.
const RANGE_SPLIT: u64 = 1 << 20;

fn obj_key(k: &str) -> String {
    k.to_string()
}

fn score(metric: u32, q: &[f32], q_norm: f32, v: &[f32]) -> f32 {
    match metric {
        METRIC_COSINE => {
            let n = crate::index::simd::l2_norm(v);
            crate::index::simd::cosine_with_norm(q, v, q_norm, n)
        }
        METRIC_IP => crate::index::simd::dot_product(q, v),
        _ => -crate::index::simd::l2_squared(q, v),
    }
}

/// The probe order: every cluster by its centroid's score, best first.
fn probe_order(head: &Head, q: &[f32]) -> Vec<usize> {
    let mut s: Vec<(usize, f32)> = (0..head.clusters.len())
        .map(|c| {
            let cent = head.centroid(c);
            let v = match head.metric {
                METRIC_COSINE | METRIC_IP => crate::index::simd::dot_product(q, cent),
                _ => -cent.iter().zip(q).map(|(a, b)| (a - b) * (a - b)).sum::<f32>(),
            };
            (c, v)
        })
        .collect();
    s.sort_by(|a, b| b.1.total_cmp(&a.1));
    s.into_iter().map(|(c, _)| c).collect()
}

struct Cand {
    cluster: usize,
    row: usize,
    estimate: f32,
}

/// The newest chain entry of `ns` (waves 1 and 2).
pub fn newest(store: &Store, ns: &NamespaceId) -> Result<ChainEntry> {
    let chain = store.list(&keys::chain_prefix(ns))?;
    let newest = chain.first().with_context(|| format!("namespace {} has no generation", ns.as_str()))?;
    ChainEntry::decode(&store.get(newest)?)
}

fn check_meta(entry: &ChainEntry, mb: &[u8]) -> Result<GenerationMeta> {
    ensure!(
        mb.len() as u64 == entry.meta.size && xxhash_rust::xxh3::xxh3_64(mb) == entry.meta.xxh3,
        "meta.json does not match its chain entry"
    );
    GenerationMeta::decode(mb)
}

/// The current generation of `ns`: its chain entry and `meta.json` (waves 1 to 3).
pub fn current(store: &Store, ns: &NamespaceId) -> Result<GenerationMeta> {
    let entry = newest(store, ns)?;
    let mb = store.get(&entry.meta.key)?;
    check_meta(&entry, &mb)
}

/// A version of a namespace: the generation's chain entry and the WAL commits above its frontier, up to the
/// commit the version names. A reader that holds one reads that version with no LIST.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Version {
    pub entry: ChainEntry,
    /// The newest commit the version includes (at least the generation's frontier).
    pub commit: u64,
}

/// The newest version of `ns` (waves 1 and 2): the chain and the WAL listed together, then the newest chain
/// entry.
pub fn latest(store: &Store, ns: &str) -> Result<Version> {
    let nsid = NamespaceId::new(ns.to_string()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let lists = store.list_many(&[keys::chain_prefix(&nsid), keys::wal_prefix(&nsid)])?;
    let newest_key = lists[0].first().with_context(|| format!("namespace {ns} has no generation"))?;
    let entry = ChainEntry::decode(&store.get(newest_key)?)?;
    let top = lists[1].iter().filter_map(|k| keys::parse_wal_commit(k).map(|p| p.0)).max().unwrap_or(0);
    Ok(Version { commit: top.max(entry.frontier.0), entry })
}

/// Answer `query` on vector field `field` of namespace `ns` at its newest version.
pub fn search(
    store: &Store,
    ns: &str,
    field: &str,
    query: &[f32],
    filter: Option<&Filter>,
    p: &Params,
) -> Result<Answer> {
    let before = store.reads();
    let v = latest(store, ns)?;
    let mut a = search_at(store, ns, &v, field, query, filter, p)?;
    let after = store.reads();
    a.reads = Reads {
        waves: after.waves - before.waves,
        gets: after.gets - before.gets,
        lists: after.lists - before.lists,
        bytes: after.bytes - before.bytes,
    };
    Ok(a)
}

/// Answer `query` at version `v`, which names every key the first wave reads.
pub fn search_at(
    store: &Store,
    ns: &str,
    v: &Version,
    field: &str,
    query: &[f32],
    filter: Option<&Filter>,
    p: &Params,
) -> Result<Answer> {
    let nsid = NamespaceId::new(ns.to_string()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let before = store.reads();
    let entry = &v.entry;
    // Commits above the generation's frontier are the tail: rows written since it, read beside meta.json and
    // scored exactly.
    let tail_keys: Vec<(u64, String)> = (entry.frontier.0 + 1..=v.commit)
        .map(|n| (n, keys::wal_commit(&nsid, crate::v2::types::Position(n))))
        .collect();
    // Wave A: meta.json, and beside it every object whose key the generation id alone names: the head, a keyword
    // filter's directory and code-copy directory, a numeric filter's footer copy. Digests are checked against
    // meta.json once it is in; the copies are optional, so a generation without them reads the long way.
    let mut wave: Vec<Range> = vec![
        (entry.meta.key.clone(), 0, u64::MAX),
        (keys::head_key(&nsid, &entry.gen_id, field), 0, u64::MAX),
    ];
    match filter {
        Some(Filter::Eq { field: f, .. }) => {
            wave.push((keys::attr_dir_key(&nsid, &entry.gen_id, field, f), 0, u64::MAX));
            wave.push((keys::copies_dir_key(&nsid, &entry.gen_id, field, f), 0, u64::MAX));
        }
        Some(Filter::Range { field: f, .. }) => {
            wave.push((keys::num_footer_key(&nsid, &entry.gen_id, field, f), 0, u64::MAX));
            wave.push((keys::copies_dir_key(&nsid, &entry.gen_id, field, f), 0, u64::MAX));
        }
        None => {}
    }
    let n_fixed = wave.len();
    wave.extend(tail_keys.iter().map(|(_, k)| (k.clone(), 0, u64::MAX)));
    let mut got = store.get_ranges_opt(&wave)?;
    let tail_bytes = got.split_off(n_fixed);
    let mut got = got.into_iter();
    let meta = check_meta(entry, &got.next().unwrap().context("meta.json is missing")?)?;
    let hb = got.next().unwrap().context("the head is missing")?;
    let extra: Vec<Option<Vec<u8>>> = got.collect();
    // The tail, oldest commit first, folded as the shard folds it (its v2/write/apply.rs): an upsert merges into
    // the row, payload keys over the stored ones and vectors by name, so an upsert that leaves out this field keeps
    // the row's vector. A row the tail did not delete first may hold generation state under what the tail wrote.
    let mut tail: HashMap<String, Option<TailRow>> = HashMap::new();
    for ((n, _), b) in tail_keys.iter().zip(tail_bytes) {
        let b = b.with_context(|| format!("BlockMissing: WAL commit {n}"))?;
        let (got_n, ops) = crate::wal::decode_commit(&b)?;
        ensure!(got_n == *n, "commit object claims {got_n} under the key of {n}");
        for op in ops {
            match op {
                crate::wal::Op::Upsert { id, vectors, payload } => {
                    let v = vectors.into_iter().find(|(f, _)| f == field).map(|(_, v)| v);
                    let row = match tail.remove(&id) {
                        None => TailRow { vector: v, payload, fresh: false },
                        Some(None) => TailRow { vector: v, payload, fresh: true },
                        Some(Some(mut r)) => {
                            r.vector = v.or(r.vector);
                            r.payload.extend(payload);
                            r
                        }
                    };
                    tail.insert(id, Some(row));
                }
                crate::wal::Op::Delete { id } => {
                    tail.insert(id, None);
                }
            }
        }
    }
    let fm = meta.fields.get(field).with_context(|| format!("no vector field {field}"))?;
    ensure!(query.len() == fm.dim as usize, "query of {} dimensions for a {}-d field", query.len(), fm.dim);
    ensure!(fm.fine.is_none(), "two-level heads are not read by this searcher yet");
    ensure!(hb.len() as u64 == fm.head.size && xxhash_rust::xxh3::xxh3_64(&hb) == fm.head.xxh3, "head digest");
    let head = format::decode_head_for(&hb, field)?;
    let scorer = Scorer::new(&head, query)?;
    let k = p.k.max(1);
    let pool = p.rerank.max(k);
    let budget = if p.budget > 0 { p.budget } else { crate::rangeread::default_code_budget(fm.rows) };
    let order = probe_order(&head, query);
    let digest_ok = |b: &[u8], o: &crate::v2::segment::ObjRef| b.len() as u64 == o.size && xxhash_rust::xxh3::xxh3_64(b) == o.xxh3;

    use Plan_ as Plan;
    let mut plan = Plan::None;
    let mut late_footer: Option<(String, crate::v2::types::BlockRef, postings::Condition)> = None;
    let mut column: Option<(String, Vec<(u64, u64, u64)>)> = None;
    if let Some(f) = filter {
        let fname = match f {
            Filter::Eq { field, .. } | Filter::Range { field, .. } => field,
        };
        let part = meta
            .postings
            .get(fname)
            .and_then(|r| r.parts.get(field))
            .with_context(|| format!("{fname} is not posted under {field}"))?;
        match (f, part.kind) {
            (Filter::Eq { value, .. }, PostingsKind::Keyword) => {
                // Wave A read these at the keys this generation's id names. A generation that carried them from
                // an earlier one names them elsewhere: then they are read at meta.json's keys, one wave later.
                let d = part.dir.as_ref().context("keyword part without a directory")?;
                let q = part.copies.as_ref().map(|c| &c.dir);
                let mut db = extra[0].clone().filter(|b| digest_ok(b, d));
                let mut qb = match q {
                    Some(q) => extra[1].clone().filter(|b| digest_ok(b, q)),
                    None => None,
                };
                let late: Vec<&crate::v2::segment::ObjRef> =
                    [(db.is_none()).then_some(d), q.filter(|_| qb.is_none())].into_iter().flatten().collect();
                if !late.is_empty() {
                    let got = store.get_ranges(&late.iter().map(|o| (o.key.clone(), 0, u64::MAX)).collect::<Vec<_>>())?;
                    for (o, b) in late.iter().zip(got) {
                        ensure!(digest_ok(&b, o), "{}: digest", o.key);
                        if std::ptr::eq(*o, d) {
                            db = Some(b);
                        } else {
                            qb = Some(b);
                        }
                    }
                }
                let db = db.context("the keyword directory")?;
                let copied = match (&part.copies, &qb) {
                    (Some(c), Some(qb)) => {
                        format::decode_attr_dir(qb)?.into_iter().find(|v| &v.value == value).map(|v| (c.body.key.clone(), v))
                    }
                    _ => None,
                };
                plan = match (format::decode_attr_dir(&db)?.into_iter().find(|v| &v.value == value), copied) {
                    (None, _) => Plan::Empty,
                    // A copy no larger than the code budget is read whole: every row of the value, estimated.
                    (Some(_), Some((key, v))) if v.region_len <= budget => {
                        Plan::Copy(key, v.region_off, v.region_len, v.list_xxh3)
                    }
                    (Some(v), _) => {
                        Plan::Set(part.body.key.clone(), v.region_off, v.region_len, v.list_xxh3, v.total as usize)
                    }
                };
            }
            (Filter::Range { gte, lt, .. }, PostingsKind::Numeric) => {
                let ft = part.footer.as_ref().context("numeric part without a footer")?;
                let cond = postings::Condition::Range { lo: gte.map(|v| (v, true)), hi: lt.map(|v| (v, false)) };
                // The code column's page table, when the part has one and it was read.
                // Read beside meta.json at the key this generation's id names; one carried from an earlier
                // generation is not used (the pages are read and probed instead).
                column = match (&part.copies, &extra[1]) {
                    (Some(c), Some(qb)) if digest_ok(qb, &c.dir) => Some((c.body.key.clone(), decode_column_dir(qb)?)),
                    _ => None,
                };
                match &extra[0] {
                    Some(fb) if fb.len() == ft.len as usize && xxhash_rust::xxh3::xxh3_64(fb) == ft.xxh3 => {
                        plan = pages_plan(&part.body.key, fb, cond, fm.rows, pool)?;
                    }
                    _ => late_footer = Some((part.body.key.clone(), ft.clone(), cond)),
                }
            }
            _ => bail!("{fname} is posted as {:?}, which this filter cannot use", part.kind),
        }
    }
    // A generation written without the footer copy reads the footer in a wave of its own.
    if let Some((key, ft, cond)) = late_footer {
        let fb = store.get_ranges(&[(ft.key.clone(), ft.off, ft.len as u64)])?.remove(0);
        ensure!(xxhash_rust::xxh3::xxh3_64(&fb) == ft.xxh3, "numeric footer digest");
        plan = pages_plan(&key, &fb, cond, fm.rows, pool)?;
    }

    // Wave B: the filter's rows (a copy region, a row set or numeric pages) and, when the filter keeps more rows
    // than the rerank pool, the code sections the unfiltered probe would read, so a broad filter needs no wave of
    // its own. Plus the payload page table when hydrating.
    let mut wave: Vec<Range> = Vec::new();
    let mut specul: Vec<usize> = Vec::new();
    // A range whose pages' codes fit the code budget is scored from the code column: every row in the range.
    let col_pages: Option<(String, Vec<(u64, u64, u64)>)> = match (&plan, &column) {
        (Plan::Pages(_, pages, ..), Some((key, dir))) => {
            let sel: Vec<(u64, u64, u64)> = pages.iter().map(|(i, _, _)| dir.get(*i).copied()).collect::<Option<_>>().context("DigestMismatch: code column shorter than the numeric pages")?;
            (sel.iter().map(|x| x.1).sum::<u64>() <= budget).then(|| (key.clone(), sel))
        }
        _ => None,
    };
    let wants_probe = match &plan {
        Plan::None => true,
        Plan::Set(.., n) | Plan::Pages(.., n) => *n > pool && col_pages.is_none(),
        Plan::Exclude(..) => true,
        Plan::Empty | Plan::Copy(..) => false,
    };
    match &plan {
        Plan::Copy(key, off, len, _) | Plan::Set(key, off, len, _, _) => wave.push((key.clone(), *off, *len)),
        Plan::Pages(key, pages, ..) | Plan::Exclude(key, pages, ..) => {
            wave.extend(pages.iter().map(|(_, o, l)| (key.clone(), *o, *l)))
        }
        Plan::None | Plan::Empty => {}
    }
    let n_pages = wave.len();
    if let Some((key, sel)) = &col_pages {
        wave.extend(sel.iter().map(|(o, l, _)| (key.clone(), *o, *l)));
    }
    let n_filter = wave.len();
    if wants_probe {
        let mut spent = 0u64;
        for &c in &order {
            if spent >= budget {
                break;
            }
            spent += head.clusters[c].code_len as u64;
            specul.push(c);
        }
        wave.extend(specul.iter().map(|&c| code_range(&head, c)));
    }
    let run = meta.payload_runs.first();
    if p.hydrate {
        let r = run.context("no payload run")?;
        wave.push((r.footer.key.clone(), r.footer.off, r.footer.len as u64));
    }
    let got = store.get_merged(&wave, p.gap, RANGE_SPLIT * 16)?;
    let (filter_b, rest) = got.split_at(n_filter);
    let (codes_b, rest) = rest.split_at(specul.len());
    let run_footer = if p.hydrate { Some(runs::decode_footer(&rest[0])?) } else { None };

    let mut mask: Option<Vec<u64>> = None;
    // Rows a broad range drops: the probe runs unmasked and leaves these out.
    let mut excluded: HashSet<u64> = HashSet::new();
    let mut cands: Vec<Cand> = Vec::new();
    let mut probed = 0usize;
    match &plan {
        Plan::Empty => mask = Some(Vec::new()),
        Plan::Copy(_, _, _, d) => {
            let b = &filter_b[0];
            ensure!(xxhash_rust::xxh3::xxh3_64(b) == *d, "code copy digest");
            let (ords, rows) = scorer.copy(&head, b)?;
            mask = Some(ords);
            cands = rows;
        }
        Plan::Set(_, _, _, d, _) => {
            ensure!(xxhash_rust::xxh3::xxh3_64(&filter_b[0]) == *d, "row set digest");
            mask = Some(postings::decode_row_set(&filter_b[0])?);
        }
        Plan::Pages(_, _, cond, _) => {
            let (page_b, code_b) = filter_b.split_at(n_pages);
            let mut set = Vec::new();
            for (i, b) in page_b.iter().enumerate() {
                let entries = postings::decode_numeric_page(b)?;
                if let Some((_, sel)) = &col_pages {
                    ensure!(xxhash_rust::xxh3::xxh3_64(&code_b[i]) == sel[i].2, "code column page digest");
                    scorer.estimate(&head, &code_b[i], &|j| entries[j].1 as usize, |j, estimate| {
                        let (v, c, r) = entries[j];
                        if cond.admits(v) {
                            cands.push(Cand { cluster: c as usize, row: r as usize, estimate });
                        }
                    })?;
                }
                for (v, c, r) in entries {
                    if cond.admits(v) {
                        set.push(postings::ordinal(c, r));
                    }
                }
            }
            set.sort_unstable();
            mask = Some(set);
        }
        Plan::Exclude(_, _, cond) => {
            for b in filter_b {
                for (v, c, r) in postings::decode_numeric_page(b)? {
                    if !cond.admits(v) {
                        excluded.insert(postings::ordinal(c, r));
                    }
                }
            }
        }
        Plan::None => {}
    }
    let is_copy = matches!(plan, Plan::Copy(..)) || col_pages.is_some();
    match &mask {
        _ if is_copy => {}
        Some(m) if m.is_empty() => {}
        // A set no larger than the rerank pool is reranked whole: the probe could keep no fewer rows.
        Some(m) if m.len() <= pool.min(EXACT_ROWS) => {
            cands = m.iter().map(|o| Cand { cluster: (o >> 32) as usize, row: *o as u32 as usize, estimate: 0.0 }).collect();
        }
        _ => {
            let keep: Option<HashSet<u64>> = mask.as_ref().map(|m| m.iter().copied().collect());
            for (&c, b) in specul.iter().zip(codes_b) {
                scorer.section(&head, c, b, keep.as_ref(), &mut cands)?;
            }
            if !excluded.is_empty() {
                cands.retain(|c| !excluded.contains(&postings::ordinal(c.cluster as u32, c.row as u32)));
            }
            probed = specul.len();
            // Wave C, only for a filter whose rows the speculative clusters cover too thinly: more clusters, best
            // first among those holding rows of the set.
            if let Some(m) = &mask {
                let mut per: HashMap<usize, usize> = HashMap::new();
                for &o in m {
                    *per.entry((o >> 32) as usize).or_default() += 1;
                }
                let cover = pool.max(k * MASK_COVER_PER_K);
                let mut covered: usize = specul.iter().filter_map(|c| per.get(c)).sum();
                let done: HashSet<usize> = specul.iter().copied().collect();
                let mut more = Vec::new();
                for &c in order.iter().filter(|c| per.contains_key(c) && !done.contains(c)) {
                    if covered >= cover {
                        break;
                    }
                    covered += per[&c];
                    more.push(c);
                }
                if !more.is_empty() {
                    let reqs: Vec<Range> = more.iter().map(|&c| code_range(&head, c)).collect();
                    for (&c, b) in more.iter().zip(store.get_merged(&reqs, p.gap, RANGE_SPLIT * 16)?) {
                        scorer.section(&head, c, &b, keep.as_ref(), &mut cands)?;
                    }
                    probed += more.len();
                }
            }
        }
    }
    if cands.len() > pool {
        cands.select_nth_unstable_by(pool, |a, b| b.estimate.total_cmp(&a.estimate));
        cands.truncate(pool);
    }
    let n_cands = cands.len();
    let mut hits = rerank(store, &head, query, cands, p.rerank_gap)?;
    // Rows whose payload is the generation's with the tail's keys over it, merged after hydration.
    let mut overlay: HashMap<String, serde_json::Map<String, serde_json::Value>> = HashMap::new();
    if !tail.is_empty() {
        let in_hits: HashSet<String> = hits.iter().map(|h| h.id.clone()).collect();
        // Under a filter, a row the tail wrote over without the filtered key is judged on its merged payload, which
        // needs the generation's payload: read those from the payload runs.
        let fkey = filter.map(|f| match f {
            Filter::Eq { field, .. } | Filter::Range { field, .. } => field.split('.').next().unwrap_or(field),
        });
        let need: Vec<String> = match fkey {
            Some(k) => tail
                .iter()
                .filter_map(|(id, r)| r.as_ref().map(|r| (id, r)))
                .filter(|(_, r)| !r.fresh && !r.payload.contains_key(k))
                .filter(|(id, r)| r.vector.is_some() || in_hits.contains(*id))
                .map(|(id, _)| id.clone())
                .collect(),
            None => Vec::new(),
        };
        let olds = gen_payloads(store, &meta.payload_runs, &need, p.gap)?;
        // The payload a filter judges: the tail's alone for a fresh row, else the generation's under the tail's.
        let merged = |id: &str, r: &TailRow| -> serde_json::Map<String, serde_json::Value> {
            let mut m = if r.fresh { serde_json::Map::new() } else { olds.get(id).cloned().unwrap_or_default() };
            m.extend(r.payload.clone());
            m
        };
        // A generation hit keeps its place when the tail upserted only other fields and payload keys.
        hits.retain(|h| match tail.get(&h.id) {
            None => true,
            Some(Some(r)) if r.vector.is_none() && !r.fresh => filter.is_none_or(|f| f.admits(&merged(&h.id, r))),
            Some(_) => false,
        });
        let qn = crate::index::simd::l2_norm(query);
        for (id, row) in &tail {
            let Some(r) = row else { continue };
            if !r.fresh {
                overlay.insert(id.clone(), r.payload.clone());
            }
            let Some(v) = &r.vector else {
                // The vector is the generation's. If the tail wrote the filtered key so that the row now matches,
                // the generation may have filtered it out before scoring, and its score is not in hand.
                if let (Some(f), Some(k)) = (filter, fkey) {
                    ensure!(
                        r.fresh || in_hits.contains(id) || !r.payload.contains_key(k) || !f.admits(&r.payload),
                        "{id}: the tail set the filtered key {k} on a row whose vector is in the generation; this \
                         searcher does not rescore generation rows for the tail yet (compact first, or read with \
                         mvs_format)"
                    );
                }
                continue;
            };
            if filter.is_some_and(|f| !f.admits(&merged(id, r))) {
                continue;
            }
            ensure!(v.len() == query.len(), "{id} in the tail has {} dimensions", v.len());
            hits.push(Hit {
                id: id.clone(),
                score: score(head.metric, query, qn, v),
                payload: (p.hydrate && r.fresh).then(|| serde_json::Value::Object(r.payload.clone())),
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    }
    hits.truncate(k);

    if let (true, Some(foot), Some(run)) = (p.hydrate, run_footer, run) {
        let mut pages: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (i, h) in hits.iter().enumerate() {
            if h.payload.is_some() {
                continue;
            }
            if let Some(pg) = foot.page_for(&h.id) {
                pages.entry(pg).or_default().push(i);
            }
        }
        let order: Vec<usize> = pages.keys().copied().collect();
        let reqs: Vec<Range> = order
            .iter()
            .map(|&pg| {
                let e = &foot.pages[pg];
                (run.obj.key.clone(), e.off, e.len as u64)
            })
            .collect();
        for (pg, b) in order.iter().zip(store.get_merged(&reqs, p.gap, RANGE_SPLIT)?) {
            for &i in &pages[pg] {
                if let Some(RunRow::Payload(row)) = runs::find_in_page(RunKind::Payload, &b, &hits[i].id)? {
                    hits[i].payload = Some(serde_json::from_slice(&row.json)?);
                }
            }
        }
    }
    if p.hydrate {
        for h in &mut hits {
            if let Some(o) = overlay.get(&h.id) {
                h.payload = Some(match h.payload.take() {
                    Some(serde_json::Value::Object(mut m)) => {
                        m.extend(o.clone());
                        serde_json::Value::Object(m)
                    }
                    _ => serde_json::Value::Object(o.clone()),
                });
            }
        }
    }

    let after = store.reads();
    Ok(Answer {
        hits,
        reads: Reads {
            waves: after.waves - before.waves,
            gets: after.gets - before.gets,
            lists: after.lists - before.lists,
            bytes: after.bytes - before.bytes,
        },
        matched: match &plan {
            Plan::Exclude(..) => Some((fm.rows as usize).saturating_sub(excluded.len())),
            _ => mask.as_ref().map(|m| m.len()),
        },
        probed_clusters: probed,
        candidates: n_cands,
    })
}

/// The generation's payload of each of `ids` that it holds, read from its payload runs, newest first (I18).
fn gen_payloads(
    store: &Store,
    runs_: &[crate::v2::segment::RunRef],
    ids: &[String],
    gap: u64,
) -> Result<HashMap<String, serde_json::Map<String, serde_json::Value>>> {
    let mut out = HashMap::new();
    if ids.is_empty() || runs_.is_empty() {
        return Ok(out);
    }
    let foots: Vec<Range> = runs_.iter().map(|r| (r.footer.key.clone(), r.footer.off, r.footer.len as u64)).collect();
    let foots = store.get_merged(&foots, gap, RANGE_SPLIT)?;
    let mut reqs: Vec<Range> = Vec::new();
    let mut wants: Vec<(usize, Vec<&String>)> = Vec::new();
    for (ri, (r, fb)) in runs_.iter().zip(&foots).enumerate() {
        let foot = runs::decode_footer(fb)?;
        let mut pages: BTreeMap<usize, Vec<&String>> = BTreeMap::new();
        for id in ids {
            if let Some(pg) = foot.page_for(id) {
                pages.entry(pg).or_default().push(id);
            }
        }
        for (pg, w) in pages {
            let e = &foot.pages[pg];
            reqs.push((r.obj.key.clone(), e.off, e.len as u64));
            wants.push((ri, w));
        }
    }
    let got = store.get_merged(&reqs, gap, RANGE_SPLIT)?;
    let mut by_run: Vec<(usize, &String, serde_json::Map<String, serde_json::Value>)> = Vec::new();
    for ((ri, w), b) in wants.iter().zip(&got) {
        for id in w {
            if let Some(RunRow::Payload(row)) = runs::find_in_page(RunKind::Payload, b, id)? {
                let v: serde_json::Value = serde_json::from_slice(&row.json)?;
                by_run.push((*ri, id, v.as_object().cloned().unwrap_or_default()));
            }
        }
    }
    // Newest run first: the first run listing an id holds its row.
    by_run.sort_by_key(|(ri, _, _)| std::cmp::Reverse(runs_[*ri].frontier.0));
    for (_, id, m) in by_run {
        out.entry(id.clone()).or_insert(m);
    }
    Ok(out)
}

/// One id's state after the tail: its vector for the searched field when an upsert carried one, and the payload
/// keys the tail wrote. `fresh` when the tail deleted the row before writing it again, so nothing of the
/// generation's row is left under it.
struct TailRow {
    vector: Option<Vec<f32>>,
    payload: serde_json::Map<String, serde_json::Value>,
    fresh: bool,
}

/// What a filter needs after wave A.
enum Plan_ {
    None,
    Empty,
    /// A copied value's region in the copies body: key, offset, length, digest.
    Copy(String, u64, u64, u64),
    /// A row set's region in the keyword body, its digest, and the value's row count.
    Set(String, u64, u64, u64, usize),
    /// Numeric pages to read (index, offset, length), the condition they are filtered by, and an upper bound on
    /// the rows.
    Pages(String, Vec<(usize, u64, u64)>, postings::Condition, usize),
    /// A range keeping most rows: the pages holding the rows it drops, and the condition.
    Exclude(String, Vec<(usize, u64, u64)>, postings::Condition),
}

/// The pages of numeric postings (`footer` decoded) a range filter reads. A range that keeps most of a field's
/// `rows` reads the pages holding the rows it drops instead, when those are fewer bytes and every row has a value
/// (a row without one is in no page, so it could not be dropped).
fn pages_plan(key: &str, footer: &[u8], cond: postings::Condition, rows: u64, pool: usize) -> Result<Plan_> {
    let foot = postings::decode_numeric_footer(footer)?;
    let pages = foot.pages_for(&cond);
    let bound: usize = pages.iter().map(|&i| foot.pages[i].n as usize).sum();
    let at = |i: usize| (i, foot.pages[i].off, foot.pages[i].len as u64);
    let drop: Vec<usize> = (0..foot.pages.len())
        .filter(|&i| !(cond.admits(foot.pages[i].first) && cond.admits(foot.pages[i].last)))
        .collect();
    let bytes = |ps: &[usize]| ps.iter().map(|&i| foot.pages[i].len as u64).sum::<u64>();
    if foot.entries == rows && bound > pool && bytes(&drop) < bytes(&pages) {
        return Ok(Plan_::Exclude(key.to_string(), drop.into_iter().map(at).collect(), cond));
    }
    Ok(Plan_::Pages(key.to_string(), pages.into_iter().map(at).collect(), cond, bound))
}

/// A code column's page table: per page `(offset, length, xxh3)` in its body.
fn decode_column_dir(b: &[u8]) -> Result<Vec<(u64, u64, u64)>> {
    ensure!(b.len() >= 12, "code column directory of {} bytes", b.len());
    let end = b.len() - 8;
    ensure!(xxhash_rust::xxh3::xxh3_64(&b[..end]) == u64::from_le_bytes(b[end..].try_into().unwrap()), "code column directory trailer");
    let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
    ensure!(4 + n * 20 == end, "code column directory of {n} pages in {} bytes", b.len());
    Ok((0..n)
        .map(|i| {
            let at = 4 + i * 20;
            (
                u64::from_le_bytes(b[at..at + 8].try_into().unwrap()),
                u32::from_le_bytes(b[at + 8..at + 12].try_into().unwrap()) as u64,
                u64::from_le_bytes(b[at + 12..at + 20].try_into().unwrap()),
            )
        })
        .collect())
}

fn code_range(head: &Head, c: usize) -> Range {
    let cl = &head.clusters[c];
    (obj_key(&head.objects[cl.object as usize].key), cl.code_off, cl.code_len as u64)
}

/// Estimates rows of one field for one query, from code sections or code copies.
struct Scorer {
    metric: u32,
    bpv: usize,
    packed: Option<(PackedRotation, crate::index::rabitq::RaBitQQueryState)>,
    padded: Option<crate::index::rabitq::RaBitQQueryState>,
    /// `rq4`: the rotated query and the sum of its components.
    rq4: Option<(Vec<f32>, f32)>,
    query: Vec<f32>,
}

impl Scorer {
    fn new(head: &Head, query: &[f32]) -> Result<Self> {
        let codes = Codes::from_tag(head.tags.get("codes")).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(match codes {
            Codes::Rq4 => {
                ensure!(head.centroid_bits == 8, "rq4 codes need 8-bit centroids");
                let rot = PackedRotation::new(head.dim as usize)?;
                let rq = rot.apply(query);
                let sum = rq.iter().sum();
                Scorer { metric: head.metric, bpv: 0, packed: None, padded: None, rq4: Some((rq, sum)), query: query.to_vec() }
            }
            Codes::PackedResidual => {
                ensure!(head.centroid_bits == 8, "packed residual codes need 8-bit centroids");
                let rot = PackedRotation::new(head.dim as usize)?;
                let st = rot.query_state(query);
                Scorer { metric: head.metric, bpv: rot.code_bytes(), packed: Some((rot, st)), padded: None, rq4: None, query: query.to_vec() }
            }
            Codes::Padded => Scorer {
                metric: head.metric,
                bpv: (head.dim as usize).next_power_of_two().max(8) / 8,
                packed: None,
                padded: Some(RaBitQCodebook::new(head.dim as usize).query_state(query)),
                rq4: None,
                query: query.to_vec(),
            },
        })
    }

    /// Estimates of a code section's rows, `cluster[i]` naming each row's head cluster; rows whose ordinal is not
    /// in `keep` are skipped. Pushes `(row index in the section, estimate)`.
    fn estimate(&self, head: &Head, bytes: &[u8], cluster: &dyn Fn(usize) -> usize, mut push: impl FnMut(usize, f32)) -> Result<()> {
        if let Some((rq, rq_sum)) = &self.rq4 {
            let sec = crate::rangeread::rq4::Rq4Section::decode(bytes, head.dim as usize)?;
            let qn = crate::index::simd::l2_norm(&self.query);
            let mut qc_cache: HashMap<usize, f32> = HashMap::new();
            for i in 0..sec.n {
                let c = cluster(i);
                let qc = *qc_cache.entry(c).or_insert_with(|| crate::index::simd::dot_product(&self.query, head.centroid(c)));
                let ip = qc + sec.estimate_residual_ip(rq, *rq_sum, i);
                let x2 = sec.norms_sq[i];
                push(
                    i,
                    match self.metric {
                        METRIC_COSINE if qn > 0.0 && x2 > 0.0 => ip / (qn * x2.sqrt()),
                        METRIC_COSINE => 0.0,
                        METRIC_IP => ip,
                        _ => -(qn * qn + x2 - 2.0 * ip),
                    },
                );
            }
            return Ok(());
        }
        match (&self.packed, &self.padded) {
            (Some((_, state)), _) => {
                let qn = state.norm_sq.sqrt();
                let sec = PackedSection::decode(bytes, self.bpv)?;
                let mut qc_cache: HashMap<usize, f32> = HashMap::new();
                for i in 0..sec.n {
                    let c = cluster(i);
                    let qc = *qc_cache.entry(c).or_insert_with(|| crate::index::simd::dot_product(&self.query, head.centroid(c)));
                    let ip = sec.estimate_ip(state, qc, i);
                    let x2 = sec.norms_sq[i];
                    push(
                        i,
                        match self.metric {
                            METRIC_COSINE if qn > 0.0 && x2 > 0.0 => ip / (qn * x2.sqrt()),
                            METRIC_COSINE => 0.0,
                            METRIC_IP => ip,
                            _ => -(state.norm_sq + x2 - 2.0 * ip),
                        },
                    );
                }
            }
            (None, Some(state)) => {
                let (sec, _) = format::decode_code_section(bytes, self.bpv)?;
                let codes = RaBitQCodes {
                    bits: sec.bits,
                    norms_sq: sec.norms_sq,
                    rotated_sums: vec![0.0; sec.n],
                    n: sec.n,
                    bytes_per_vec: self.bpv,
                };
                for i in 0..codes.n {
                    push(
                        i,
                        match self.metric {
                            METRIC_COSINE => state.estimate_cosine(&codes, i),
                            METRIC_IP => state.estimate_ip(&codes, i),
                            _ => -state.estimate_l2sq(&codes, i),
                        },
                    );
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Candidates from cluster `c`'s code section, restricted to `keep`.
    fn section(&self, head: &Head, c: usize, bytes: &[u8], keep: Option<&HashSet<u64>>, out: &mut Vec<Cand>) -> Result<()> {
        ensure!(xxhash_rust::xxh3::xxh3_64(bytes) == head.clusters[c].code_xxh3, "code section {c} digest");
        self.estimate(head, bytes, &|_| c, |row, estimate| {
            if keep.is_none_or(|s| s.contains(&postings::ordinal(c as u32, row as u32))) {
                out.push(Cand { cluster: c, row, estimate });
            }
        })
    }

    /// Every row of a code copy region: its ordinals and candidates.
    fn copy(&self, head: &Head, region: &[u8]) -> Result<(Vec<u64>, Vec<Cand>)> {
        ensure!(region.len() >= 4, "code copy region of {} bytes", region.len());
        let n = u32::from_le_bytes(region[..4].try_into().unwrap()) as usize;
        let at = 4 + n * 8;
        ensure!(region.len() >= at, "code copy region too short for {n} ordinals");
        let ords: Vec<u64> = region[4..at].chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
        for o in &ords {
            let c = (o >> 32) as usize;
            ensure!(c < head.clusters.len() && (*o as u32) < head.clusters[c].n, "DigestMismatch: copied ordinal past the head");
        }
        let mut cands = Vec::with_capacity(n);
        self.estimate(head, &region[at..], &|i| (ords[i] >> 32) as usize, |i, estimate| {
            cands.push(Cand { cluster: (ords[i] >> 32) as usize, row: ords[i] as u32 as usize, estimate });
        })?;
        ensure!(cands.len() == n, "code copy holds {} rows for {n} ordinals", cands.len());
        Ok((ords, cands))
    }
}

/// The rerank wave: the candidates' f16 rerank rows, adjacent rows in one range, scored exactly; best first.
fn rerank(store: &Store, head: &Head, query: &[f32], cands: Vec<Cand>, gap_rows: u64) -> Result<Vec<Hit>> {
    let mut by_object: BTreeMap<u32, Vec<(u64, u64, usize)>> = BTreeMap::new();
    for (i, c) in cands.iter().enumerate() {
        let cl = head.clusters.get(c.cluster).context("candidate past the head")?;
        ensure!((c.row as u32) < cl.n, "candidate row past its cluster");
        let rb = cl.row_bytes as u64;
        by_object.entry(cl.object).or_default().push((cl.rerank_off + c.row as u64 * rb, rb, i));
    }
    let mut runs_: Vec<(u32, u64, u64, Vec<(u64, usize)>)> = Vec::new();
    for (obj, mut rows) in by_object {
        rows.sort_unstable();
        let mut cur: Option<(u64, u64, Vec<(u64, usize)>)> = None;
        for (off, rb, i) in rows {
            match &mut cur {
                Some((s, end, m)) if off <= *end + gap_rows * rb && off + rb - *s <= RANGE_SPLIT => {
                    *end = (*end).max(off + rb);
                    m.push((off, i));
                }
                _ => {
                    if let Some((s, e, m)) = cur.take() {
                        runs_.push((obj, s, e, m));
                    }
                    cur = Some((off, off + rb, vec![(off, i)]));
                }
            }
        }
        if let Some((s, e, m)) = cur {
            runs_.push((obj, s, e, m));
        }
    }
    let reqs: Vec<Range> =
        runs_.iter().map(|(o, s, e, _)| (obj_key(&head.objects[*o as usize].key), *s, e - s)).collect();
    let fetched = store.get_ranges(&reqs)?;
    let dim = head.dim as usize;
    let qn = crate::index::simd::l2_norm(query);
    let mut v = vec![0f32; dim];
    let mut out = Vec::with_capacity(cands.len());
    for ((_, s, _, m), bytes) in runs_.iter().zip(&fetched) {
        for &(off, i) in m {
            let rb = head.clusters[cands[i].cluster].row_bytes as usize;
            let at = (off - s) as usize;
            let row = bytes.get(at..at + rb).context("short rerank range")?;
            let id = format::read_rerank_row(row, dim, &mut v)?;
            out.push(Hit { id, score: score(head.metric, query, qn, &v), payload: None });
        }
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}
