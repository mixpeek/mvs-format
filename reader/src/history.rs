//! `mvs history` — the audit trail, and the CDC surface.
//!
//! MVS-PITR-DESIGN §6: "`mvs history --point <id>` is WalTail plus a filter, and
//! it is also the CDC surface the format review §2.6 says the WAL already won. The
//! audit-trail reader and the CDC reader are the same code."
//!
//! WHAT THIS READS AND WHAT IT CANNOT. Shipped WAL only. Entries still in the
//! live WAL on a shard's disk are not in object storage yet and this crate does
//! not talk to a shard, so the tail of history is invisible here BY
//! CONSTRUCTION. That is stated in the output rather than left for a caller to
//! discover, because "no entries for this point" and "no entries for this point
//! in the part I can see" are different answers and only one of them is safe to
//! act on.
//!
//! THE WINDOW IS ALSO BOUNDED BELOW, by WAL gc. Entries below the retention
//! floor were collected once their state was folded into a snapshot, so an empty
//! result for an old point means the history was collected rather than that
//! nothing happened. Both bounds are reported with every answer.

use crate::format::{wal, wal_entry};
use crate::prefix::Dataset;
use anyhow::Result;
use serde::Serialize;

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub from_seq: Option<u64>,
    pub to_seq: Option<u64>,
    pub point_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct History {
    pub namespace_id: String,
    pub shard_id: String,
    pub entries: Vec<wal_entry::Entry>,
    /// The lowest seq any SHIPPED segment could hold, from segment names. An
    /// empty result above this is a real absence; below it, history was
    /// collected.
    pub visible_from_seq: Option<u64>,
    /// The shipped highwater. Entries above it exist only on a shard's disk.
    pub visible_to_seq: Option<u64>,
    /// Segments that could not be read, by name and reason. Distinct from
    /// absent, and load-bearing: an unreadable segment means the entries it held
    /// are missing from this answer, so a filter that matched nothing may have
    /// matched something in there.
    pub unreadable_segments: Vec<(String, String)>,
    /// Segments whose final frame was partial. Expected after a crash.
    pub torn_segments: Vec<String>,
    /// How many entries were read before filtering, so a caller can tell an
    /// empty filter result from an empty window.
    pub scanned: usize,
}

pub async fn read(ds: &Dataset, f: &Filter) -> Result<History> {
    let mut segments: Vec<u64> = Vec::new();
    let mut unreadable = Vec::new();
    for name in ds.list(&ds.wal_prefix()).await? {
        if let Some(from) = wal::segment_from_seq(&name) {
            segments.push(from);
        }
    }
    segments.sort_unstable();

    let highwater = match ds
        .get_if_present(&format!("{}/highwater.json", ds.wal_prefix()))
        .await?
    {
        Some(b) => wal::parse_highwater(&b).ok().map(|h| h.highwater),
        None => None,
    };

    let mut entries = Vec::new();
    let mut torn = Vec::new();
    let mut scanned = 0usize;
    for from in &segments {
        // SKIP BY NAME WHERE IT IS SOUND TO. A segment whose own start is above
        // the requested ceiling holds nothing wanted, and not fetching it is the
        // difference between reading one object and reading a retention window.
        // The floor cannot be used the same way: a segment starting BELOW
        // `from_seq` may still hold entries above it.
        if let Some(to) = f.to_seq {
            if *from > to {
                continue;
            }
        }
        let name = format!("{from:010}.wal");
        let key = format!("{}/{}", ds.wal_prefix(), name);
        let Some(bytes) = ds.get_if_present(&key).await? else {
            unreadable.push((name, "listed but absent when read".to_string()));
            continue;
        };
        match wal_entry::parse_segment(&bytes) {
            Ok(seg) => {
                if seg.torn_tail_bytes > 0 {
                    torn.push(name);
                }
                scanned += seg.entries.len();
                for e in seg.entries {
                    if f.from_seq.is_some_and(|lo| e.seq < lo) {
                        continue;
                    }
                    if f.to_seq.is_some_and(|hi| e.seq > hi) {
                        continue;
                    }
                    if let Some(p) = &f.point_id {
                        if e.point_id.as_deref() != Some(p.as_str()) {
                            continue;
                        }
                    }
                    entries.push(e);
                }
            }
            Err(e) => unreadable.push((name, format!("{e:#}"))),
        }
    }
    // Ordering is by SEQ, always. `occurred_at` is not ordering: a clock step
    // can make it locally non-monotonic and that is stated behaviour, so sorting
    // on it would reorder a history the shard applied in seq order.
    entries.sort_by_key(|e| e.seq);

    Ok(History {
        namespace_id: ds.namespace_id.clone(),
        shard_id: ds.shard_id.clone(),
        entries,
        visible_from_seq: segments.first().copied(),
        visible_to_seq: highwater,
        unreadable_segments: unreadable,
        torn_segments: torn,
        scanned,
    })
}

pub fn render(h: &History, f: &Filter) -> String {
    let mut o = format!("history for {}/{}\n", h.namespace_id, h.shard_id);
    o.push_str(&format!(
        "  visible window     {}..={}   (SHIPPED WAL ONLY)\n",
        h.visible_from_seq
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".into()),
        h.visible_to_seq
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".into()),
    ));
    o.push_str(&format!(
        "  {} entr(ies) scanned, {} shown\n\n",
        h.scanned,
        h.entries.len()
    ));
    for e in &h.entries {
        o.push_str(&format!(
            "  seq {:<12} v{:<4} {:<22} {:<28} {}\n",
            e.seq,
            e.version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".into()),
            e.op,
            e.point_id.clone().unwrap_or_else(|| "-".into()),
            e.occurred_at
                .map(|t| t.to_string())
                .unwrap_or_else(|| "no occurred_at (pre-v2)".into())
        ));
    }
    if !h.unreadable_segments.is_empty() {
        o.push_str(&format!(
            "\n{} segment(s) could not be read, so entries they held are MISSING from \
             the answer above:\n",
            h.unreadable_segments.len()
        ));
        for (n, why) in &h.unreadable_segments {
            o.push_str(&format!("  {n}: {why}\n"));
        }
    }
    if !h.torn_segments.is_empty() {
        o.push_str(&format!(
            "\n{} segment(s) end in a partial frame (a writer died mid-append; the \
             entries before it are intact): {}\n",
            h.torn_segments.len(),
            h.torn_segments.join(", ")
        ));
    }
    // THE BOUNDS, on every answer including an empty one. An empty result reads
    // as "this never happened" unless the reader is told what it could not see.
    if h.entries.is_empty() {
        o.push_str("\nNo entries matched. This is not the same as nothing having happened:\n");
        if f.point_id.is_some() {
            o.push_str("  - the point may have been written before the visible window\n");
        }
        o.push_str(
            "  - entries below the window were collected by WAL gc once their state was \
             folded into a snapshot\n  - entries above the window are still on a shard's \
             disk and have not shipped; this reader does not talk to a shard\n",
        );
    }
    o
}
