//! `mvs homes`: invariant I15 (single home) at the scale of a shared dataset.
//!
//! `fsck` loads every parsed blob of every index into memory before it checks
//! anything. On the shared primary (about 3,200 indexes, 9,100 partitions,
//! 6.7 GB) that held 12.6 GB and produced nothing in two hours. This reads one
//! index at a time, keeps only each blob's partition id and live point ids,
//! prints one JSON line per index as soon as that index is done, and drops it.
//! The decision is [`tally`], the same function `fsck`'s I15 uses, so the two
//! cannot disagree about what a home is.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use serde::Serialize;

use crate::format::{digest, manifest, partition};
use crate::prefix::Dataset;

/// What [`tally`] found in one index.
#[derive(Debug, Default)]
pub struct Tally {
    /// Live points with at least one row in a partition the manifest names.
    pub points: usize,
    /// Points with more than one live row in manifest partitions.
    pub multi: Vec<(String, Vec<u32>)>,
    /// Points live only in partitions the manifest does not name.
    pub orphan_only: Vec<(String, Vec<u32>)>,
}

/// Single home over one index. `parts` is `(partition_id, live point ids)` for
/// every parsed blob; `declared` is the partition ids the manifest names.
pub fn tally(declared: &BTreeSet<u32>, parts: &[(u32, Vec<String>)]) -> Tally {
    let mut homes: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    let mut orphan_rows: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (pid, ids) in parts {
        let target = if declared.contains(pid) {
            &mut homes
        } else {
            &mut orphan_rows
        };
        for id in ids {
            target.entry(id.as_str()).or_default().push(*pid);
        }
    }
    Tally {
        points: homes.len(),
        multi: homes
            .iter()
            .filter(|(_, v)| v.len() > 1)
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        orphan_only: orphan_rows
            .iter()
            .filter(|(k, _)| !homes.contains_key(*k))
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    }
}

/// Live ids of a parsed blob: ids minus the deleted rows.
pub fn live_ids(p: &partition::PartitionBlob) -> Vec<String> {
    let deleted: BTreeSet<u32> = p.deleted_rows.iter().copied().collect();
    p.point_ids
        .iter()
        .enumerate()
        .filter(|(row, _)| !deleted.contains(&(*row as u32)))
        .map(|(_, id)| id.clone())
        .collect()
}

/// Partition ids a manifest names, from its `{id:06}.bin` basenames.
pub fn declared_ids(files: &[String]) -> BTreeSet<u32> {
    files
        .iter()
        .filter_map(|f| f.strip_suffix(".bin").and_then(|n| n.parse().ok()))
        .collect()
}

/// One JSON line per index.
#[derive(Debug, Serialize)]
pub struct IndexHomes {
    pub index: String,
    /// `pass`, `fail` or `could_not_measure`.
    pub verdict: &'static str,
    pub why: Option<String>,
    pub partitions_declared: usize,
    pub blobs_present: usize,
    pub live_points: usize,
    pub multi_homed: usize,
    pub multi_rows: usize,
    pub orphan_only: usize,
    pub unparsable: Vec<String>,
    pub examples_multi: Vec<String>,
    pub examples_orphan: Vec<String>,
}

fn examples(v: &[(String, Vec<u32>)]) -> Vec<String> {
    v.iter()
        .take(5)
        .map(|(id, p)| format!("{id} in {p:?}"))
        .collect()
}

async fn one_index(
    ds: Arc<Dataset>,
    meta_root: &str,
    snap: &str,
    name: &str,
    concurrency: usize,
) -> Result<IndexHomes> {
    let mut out = IndexHomes {
        index: name.to_string(),
        verdict: "could_not_measure",
        why: None,
        partitions_declared: 0,
        blobs_present: 0,
        live_points: 0,
        multi_homed: 0,
        multi_rows: 0,
        orphan_only: 0,
        unparsable: Vec::new(),
        examples_multi: Vec::new(),
        examples_orphan: Vec::new(),
    };
    let mpath = format!("{meta_root}/indexes/{name}/manifest.bin");
    let declared = match ds.get_if_present(&mpath).await? {
        Some(b) => match manifest::parse(digest::open(&b).body)?
            .header
            .partition_files
        {
            Some(files) => declared_ids(&files),
            None => {
                out.why = Some("manifest declares no partition_files".into());
                return Ok(out);
            }
        },
        None => {
            out.why = Some("no manifest object".into());
            return Ok(out);
        }
    };
    out.partitions_declared = declared.len();
    let ppath = format!("{snap}/indexes/{name}/partitions");
    let blobs: Vec<String> = ds
        .list(&ppath)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n.ends_with(".bin"))
        .collect();
    out.blobs_present = blobs.len();

    let mut parts: Vec<(u32, Vec<String>)> = Vec::with_capacity(blobs.len());
    let sem = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
    let mut set = tokio::task::JoinSet::new();
    for blob in blobs {
        let ds = ds.clone();
        let key = format!("{ppath}/{blob}");
        let sem = sem.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let parsed = match ds.get(&key).await {
                Ok(bytes) => partition::parse(digest::open(&bytes).body)
                    .map(|p| (p.partition_id, live_ids(&p)))
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            (blob, parsed)
        });
    }
    while let Some(joined) = set.join_next().await {
        let (blob, parsed) = joined?;
        match parsed {
            Ok(p) => parts.push(p),
            Err(e) => out.unparsable.push(format!("{blob}: {e}")),
        }
    }
    let t = tally(&declared, &parts);
    out.live_points = t.points;
    out.multi_homed = t.multi.len();
    out.multi_rows = t.multi.iter().map(|(_, v)| v.len()).sum();
    out.orphan_only = t.orphan_only.len();
    out.examples_multi = examples(&t.multi);
    out.examples_orphan = examples(&t.orphan_only);
    out.verdict = if !t.multi.is_empty() || !t.orphan_only.is_empty() {
        "fail"
    } else if !out.unparsable.is_empty() {
        out.why = Some("blobs unparsable, so homes are unknown".into());
        "could_not_measure"
    } else {
        "pass"
    };
    Ok(out)
}

/// Scan every index the live metadata root names, emitting one line each as
/// it completes (completion order, not name order). `index_concurrency`
/// indexes are read at once, each with `concurrency` blob reads in flight: on
/// a shared dataset of about 3,200 indexes the per-index round trips dominate,
/// so one index at a time took about 4.5 hours.
/// Returns `(indexes, failing, unmeasured)`.
pub async fn scan(
    ds: Dataset,
    only: Option<&str>,
    concurrency: usize,
    index_concurrency: usize,
    mut emit: impl FnMut(&IndexHomes),
) -> Result<(usize, usize, usize)> {
    let gen_id = crate::fsck::live_generation(&ds).await?;
    let meta_root = Arc::new(ds.metadata_root(gen_id.as_deref()));
    let snap = Arc::new(ds.snapshot_prefix());
    let mut names = ds.list(&format!("{meta_root}/indexes")).await?;
    if let Some(o) = only {
        names.retain(|n| n == o);
    }
    let ds = Arc::new(ds);
    let sem = Arc::new(tokio::sync::Semaphore::new(index_concurrency.max(1)));
    let mut set = tokio::task::JoinSet::new();
    for name in names {
        let (ds, meta_root, snap, sem) = (ds.clone(), meta_root.clone(), snap.clone(), sem.clone());
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            one_index(ds, &meta_root, &snap, &name, concurrency).await
        });
    }
    let (mut n, mut failing, mut unmeasured) = (0, 0, 0);
    while let Some(joined) = set.join_next().await {
        let r = joined??;
        n += 1;
        match r.verdict {
            "fail" => failing += 1,
            "could_not_measure" => unmeasured += 1,
            _ => {}
        }
        emit(&r);
    }
    Ok((n, failing, unmeasured))
}
