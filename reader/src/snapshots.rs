//! `mvs snapshots` — the generations, as the COMMIT CHAIN sees them.
//!
//! MVS-PITR-DESIGN §6: "generations: id, version, committed_at".
//!
//! THE CHAIN IS THE SOURCE, NOT THE `gen/` DIRECTORY LISTING, and the difference
//! is the whole reason this reads the way it does. A directory under `gen/` is a
//! generation that was WRITTEN. A chain entry is a generation that was
//! COMMITTED. They come apart in exactly the case an operator is looking at this
//! output to understand: a writer that died mid-publish leaves the directory and
//! no entry, and listing directories would show it as a restorable target it is
//! not.
//!
//! So an UNCOMMITTED generation is reported, and reported as uncommitted, rather
//! than either hidden or listed alongside the real ones.

use crate::format::generation;
use crate::prefix::Dataset;
use anyhow::Result;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Generation {
    pub gen_id: String,
    /// The `(epoch, seq)` the chain entry's name encodes. Ordering is by epoch
    /// FIRST, so a deposed writer's higher seq under a stale epoch loses.
    pub epoch: Option<u64>,
    pub seq: Option<u64>,
    pub committed: bool,
    /// True for the entry that resolves as the chain head, which is what a
    /// reader would actually load today.
    pub is_head: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Snapshots {
    pub namespace_id: String,
    pub shard_id: String,
    pub generations: Vec<Generation>,
    /// Chain entries whose name or body could not be read. Distinct from
    /// absent: an unreadable entry means the chain cannot be ordered with
    /// confidence, and collapsing it into "no generations" would let corruption
    /// read as a pre-cutover dataset.
    pub unreadable_entries: Vec<String>,
}

pub async fn read(ds: &Dataset) -> Result<Snapshots> {
    let mut committed: Vec<(u64, u64, String)> = Vec::new();
    let mut unreadable = Vec::new();

    // `list` returns NAMES, not keys. Reading them as keys yields an absent
    // object for every entry, which renders as "no generations" and is
    // indistinguishable from a pre-cutover dataset.
    for name in ds.list(&ds.commit_chain_prefix()).await? {
        let Some((epoch, seq)) = generation::chain_entry_coord(&name) else {
            unreadable.push(name);
            continue;
        };
        let key = format!("{}/{}", ds.commit_chain_prefix(), name);
        match ds.get_if_present(&key).await? {
            Some(bytes) => match generation::commit_generation(&bytes) {
                Some(g) => committed.push((epoch, seq, g)),
                // Named something unreadable, which is not the same as naming
                // nothing. Reported rather than skipped.
                None => unreadable.push(name),
            },
            None => unreadable.push(name),
        }
    }

    // Epoch first, then seq: that is the chain's own ordering rule and the head
    // is the maximum under it.
    committed.sort_unstable();
    let head_gen = committed.last().map(|(_, _, g)| g.clone());

    let mut generations: Vec<Generation> = committed
        .iter()
        .map(|(epoch, seq, g)| Generation {
            gen_id: g.clone(),
            epoch: Some(*epoch),
            seq: Some(*seq),
            committed: true,
            is_head: Some(g) == head_gen.as_ref(),
        })
        .collect();

    // Directories with no chain entry. Listed LAST and flagged, because they are
    // the ones a naive listing would have shown as restorable.
    let committed_ids: std::collections::BTreeSet<&str> =
        generations.iter().map(|g| g.gen_id.as_str()).collect();
    let mut orphans: Vec<String> = Vec::new();
    for id in ds.list(&ds.generation_prefix()).await? {
        if !id.is_empty() && !committed_ids.contains(id.as_str()) && !orphans.contains(&id) {
            orphans.push(id);
        }
    }
    orphans.sort();
    for id in orphans {
        generations.push(Generation {
            // The seq is still readable from the DIRECTORY name even with no
            // chain entry, which is worth showing: it tells an operator when the
            // abandoned write happened.
            seq: generation::generation_id_seq(&id),
            gen_id: id,
            epoch: None,
            committed: false,
            is_head: false,
        });
    }

    Ok(Snapshots {
        namespace_id: ds.namespace_id.clone(),
        shard_id: ds.shard_id.clone(),
        generations,
        unreadable_entries: unreadable,
    })
}

pub fn render(s: &Snapshots) -> String {
    let mut o = format!("generations for {}/{}\n", s.namespace_id, s.shard_id);
    if s.generations.is_empty() {
        o.push_str(
            "  none. This dataset predates the gen/ metadata move cutover and its metadata is at \
             latest/, which is a valid state and not an empty tree\n",
        );
    }
    for g in &s.generations {
        o.push_str(&format!(
            "  {:<28} epoch {:<8} seq {:<12} {}{}\n",
            g.gen_id,
            g.epoch.map(|e| e.to_string()).unwrap_or_else(|| "-".into()),
            g.seq.map(|e| e.to_string()).unwrap_or_else(|| "-".into()),
            if g.committed {
                "committed"
            } else {
                "UNCOMMITTED (written, never published; not a restore target)"
            },
            if g.is_head { "  <- head" } else { "" }
        ));
    }
    if !s.unreadable_entries.is_empty() {
        o.push_str(&format!(
            "\n{} chain entr(ies) could not be read, so the ordering above is not \
             trustworthy:\n",
            s.unreadable_entries.len()
        ));
        for e in &s.unreadable_entries {
            o.push_str(&format!("  {e}\n"));
        }
    }
    o
}
