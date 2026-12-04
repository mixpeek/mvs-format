//! `mvs inspect` — the metadata tree as JSON, and `mvs dump` — rows as JSONL.

use crate::format::{manifest, meta, partition, wal};
use crate::prefix::Dataset;
use anyhow::Result;
use serde_json::json;

/// The whole metadata tree, without opening a single partition body.
///
/// This is the cheap read: meta, manifests, blob listings, the WAL frontier and
/// the lease. It answers "what is in this prefix" for an operator holding
/// nothing but a bucket path.
pub async fn inspect(ds: &Dataset) -> Result<serde_json::Value> {
    let snap = ds.snapshot_prefix();
    let meta_val = match ds.get_if_present(&format!("{snap}/meta.json")).await? {
        Some(b) => match meta::parse(&b) {
            Ok(m) => json!({
                "present": true,
                "format": m.format,
                "namespace_id": m.namespace_id,
                "shard_id": m.shard_id,
                "point_count": m.point_count,
                "snapshot_size": m.snapshot_size,
                "created_at": m.created_at,
                "last_compacted_seq": m.last_compacted_seq(),
                "keyword_index_covered_seq": m.keyword_index_covered_seq(),
                // Carried, not dropped: MSF-SPEC section 7 open item 1 has not
                // enumerated the extra-key set, so an inspector that showed only
                // the pinned half would hide the part an operator most needs to
                // see when something is unfamiliar.
                "other_keys": m.extra,
            }),
            Err(e) => json!({ "present": true, "parse_error": e.to_string() }),
        },
        None => json!({ "present": false }),
    };

    let mut indexes = Vec::new();
    for name in ds
        .list(&format!("{snap}/indexes"))
        .await
        .unwrap_or_default()
    {
        let man = match ds
            .get_if_present(&format!("{snap}/indexes/{name}/manifest"))
            .await?
        {
            Some(b) => match manifest::parse(crate::format::digest::open(&b).body) {
                Ok(m) => json!({
                    "present": true,
                    "envelope_version": m.version,
                    "dim": m.header.dim,
                    "metric": m.header.metric,
                    "total_points": m.header.total_points,
                    "partition_count": m.header.partition_count,
                    "declares_partition_files": m.header.partition_files.is_some(),
                    "partition_files_len": m.header.partition_files.as_ref().map(|v| v.len()),
                    "pq_m": m.header.pq_m,
                    "pq_nbits": m.header.pq_nbits,
                    "other_keys": m.header.extra,
                }),
                Err(e) => json!({ "present": true, "parse_error": e.to_string() }),
            },
            None => json!({ "present": false }),
        };
        let blobs = ds
            .list(&format!("{snap}/indexes/{name}/partitions"))
            .await
            .unwrap_or_default();
        indexes.push(json!({
            "name": name,
            "manifest": man,
            "blob_count": blobs.iter().filter(|b| b.ends_with(".bin")).count(),
        }));
    }

    let walp = ds.wal_prefix();
    let mut segs: Vec<u64> = ds
        .list(&walp)
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|n| wal::segment_from_seq(n))
        .collect();
    segs.sort_unstable();
    let highwater = match ds.get_if_present(&format!("{walp}/highwater.json")).await? {
        Some(b) => wal::parse_highwater(&b).ok().map(|h| h.highwater),
        None => None,
    };
    let leader = match ds.get_if_present(&ds.leader_key()).await? {
        Some(b) => wal::parse_leader(&b).ok().map(
            |l| json!({ "pod_identity": l.pod_identity, "promoted_at_epoch": l.promoted_at_epoch }),
        ),
        None => None,
    };

    Ok(json!({
        "namespace_id": ds.namespace_id,
        "shard_id": ds.shard_id,
        "meta": meta_val,
        "indexes": indexes,
        "wal": {
            "segment_count": segs.len(),
            "first_from_seq": segs.first(),
            "last_from_seq": segs.last(),
            "shipped_highwater": highwater,
            // Stated here as well as in fsck, because an operator reading
            // inspect output should not conclude the WAL is contiguous from a
            // segment count.
            "note": "segment names carry from_seq only; interior contiguity is not checkable from the listing",
        },
        "leader": leader,
    }))
}

/// One JSONL row per point, from the partition blobs.
///
/// SCOPE: this dumps what the INDEX side knows — point id, which partition and
/// row it sits in, and whether that row carries a raw vector, PQ codes or
/// RaBitQ. It does not dump payloads, because `payloads.bin`'s encoding is
/// MSF-SPEC section 7 open item 1 and is not pinned. Emitting a partial payload
/// decode as if it were the record would be worse than emitting none.
pub async fn dump_jsonl(
    ds: &Dataset,
    index_name: &str,
    out: &mut impl std::io::Write,
) -> Result<usize> {
    let snap = ds.snapshot_prefix();
    let ppath = format!("{snap}/indexes/{index_name}/partitions");
    let mut rows = 0usize;
    let mut blobs = ds.list(&ppath).await.unwrap_or_default();
    blobs.sort();
    for blob in blobs.iter().filter(|b| b.ends_with(".bin")) {
        let key = format!("{ppath}/{blob}");
        let bytes = ds.get(&key).await?;
        // MSF-SPEC 3.10: a dump reads the body in front of any digest footer,
        // and refuses a member whose footer does not verify rather than
        // printing rows from damaged bytes.
        let opened = crate::format::digest::open(&bytes);
        if opened.verdict.is_failure() {
            anyhow::bail!(
                "{key}: member digest check failed ({:?}); refusing to dump damaged bytes",
                opened.verdict
            );
        }
        let p = partition::parse(opened.body)?;
        let deleted: std::collections::BTreeSet<u32> = p.deleted_rows.iter().copied().collect();
        for (row, id) in p.point_ids.iter().enumerate() {
            let line = json!({
                "point_id": id,
                "index": index_name,
                "partition_id": p.partition_id,
                "row": row,
                "deleted": deleted.contains(&(row as u32)),
                "has_raw_vector": p.has_raw_vectors,
                "has_pq_code": p.has_pq_codes,
                "has_rabitq": p.has_rabitq,
                "dim": p.dim,
            });
            writeln!(out, "{line}")?;
            rows += 1;
        }
    }
    Ok(rows)
}
