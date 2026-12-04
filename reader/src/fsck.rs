//! `mvs fsck`: MSF-SPEC § 4 invariants I1 through I8, plus the later
//! additions (I10 to I12, and I14 member digests from § 3.10).
//!
//! Every rule is checkable from the objects alone, without the shard. Each one
//! has drawn blood in production and § 4 cites the incident, so nothing here
//! relaxes a rule without that incident being visible next to it.
//!
//! THE THREE-VALUED DISCIPLINE. Each check reports `Pass`, `Fail`, or
//! `CouldNotMeasure`, and the last one never renders as the first. A validator
//! that collapses "I could not check" into "clean" is the shape behind every
//! confident zero in this repo's incident history, and it is worse than no
//! validator because it is trusted.

use crate::format::{
    digest, generation, lineage, manifest, meta, partition, serving, shardbin, wal, wal_entry,
};
use crate::prefix::Dataset;
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    /// The check did not run, or ran without enough information to conclude.
    /// This is NOT a pass and must never be rendered as one.
    CouldNotMeasure,
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    /// `I1`..`I8`.
    pub invariant: &'static str,
    pub verdict: Verdict,
    /// What the check concluded, in one line an operator can act on.
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub namespace_id: String,
    pub shard_id: String,
    /// the metadata root this run validated, named. Every
    /// artifact-absent finding is only actionable next to WHERE the validator
    /// looked: "no meta.json" reads as a missing artifact and can equally mean
    /// the validator read the wrong prefix, and before this the report could
    /// not tell those apart.
    pub validated_root: String,
    pub findings: Vec<Finding>,
    /// How many objects the load actually read.
    ///
    /// ZERO IS THE ONE ANSWER THAT MUST NOT LOOK CLEAN. Point fsck at a prefix
    /// that does not exist, or at the wrong namespace, and every check returns
    /// could_not_measure for want of an input: the report is all-unmeasured,
    /// nothing failed, and without this counter it reads as a healthy tree with
    /// some unpinnable invariants. That is a confident nothing answering an
    /// absence question, which is the failure this whole crate is built against,
    /// and it would be embarrassing to ship it in the validator.
    pub objects_read: usize,
}

impl Report {
    /// Did the target look like a dataset at all?
    pub fn found_a_dataset(&self) -> bool {
        self.objects_read > 0
    }
}

impl Report {
    pub fn failed(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.verdict == Verdict::Fail)
            .count()
    }

    pub fn unmeasured(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.verdict == Verdict::CouldNotMeasure)
            .count()
    }

    fn push(&mut self, invariant: &'static str, verdict: Verdict, detail: impl Into<String>) {
        self.findings.push(Finding {
            invariant,
            verdict,
            detail: detail.into(),
        });
    }
}

/// Everything fsck reads once, so each invariant works from the same snapshot of
/// the world rather than re-listing and possibly disagreeing with itself.
pub(crate) struct Loaded {
    pub(crate) meta: Option<meta::Meta>,
    /// index name -> (manifest, blobs actually present, parsed blobs)
    pub(crate) indexes: Vec<LoadedIndex>,
    pub(crate) shard_bin: Option<Vec<u8>>,
    pub(crate) wal_segments: Vec<u64>,
    /// I5 interior: `from_seq -> to_seq`, read from `.abut` SIDECAR
    /// NAMES (MSF-SPEC 3.5.1). Pure listing, which is the property the whole
    /// mechanism exists for: this reader gains no dependency and reads no
    /// segment bytes to check abutment.
    pub(crate) wal_sidecars: BTreeMap<u64, u64>,
    /// I5 interior: whether `abutment.ready` is present.
    ///
    /// THIS ONE OBJECT IS THE WHOLE TRANSITION. Before it, a segment with no
    /// sidecar is UNMEASURED pending backfill. After it, the same absence is a
    /// FINDING. Nothing else changes meaning.
    pub(crate) abutment_ready: bool,
    pub(crate) highwater: Option<u64>,
    /// how far back the generations say the WAL must reach. Read from
    /// NAMES during load, so I5 does not re-list the store.
    pub(crate) replay_floor: generation::ReplayFloor,
    pub(crate) leader: Option<wal::Leader>,
    /// I10: artifacts the tree REFERENCES, with what we could establish
    /// about each. Resolved during load so I10 does not re-read the store.
    pub(crate) referenced: Vec<ReferencedArtifact>,
    /// bytes of shipped WAL this load decoded to find control-op
    /// artifact references. Reported so the cost of the answer is visible.
    pub(crate) wal_bytes_scanned: usize,
    /// References that name no placeable key (MSF-SPEC 3.8: lowercase 64-hex
    /// only). NEVER normalised: lowercasing mints a second key for the same
    /// bytes, and then a sweep deletes the copy nobody is holding.
    pub(crate) malformed_artifact_refs: Vec<(u64, String)>,
    /// Segments the entry decoder could not read. Distinct from empty: treating
    /// them as empty drops every reference they held from the root set.
    pub(crate) undecodable_wal_segments: Vec<(String, String)>,
    /// which metadata root this load actually read. Carried so a
    /// finding about an absent artifact can say WHERE it looked, which is the
    /// difference between "the dataset is incomplete" and "the validator read
    /// the wrong prefix".
    pub(crate) root: generation::ValidationRoot,
    /// I11: the live lineage this shard publishes, from owner.json.
    /// `None` for the document being absent; a present document with no
    /// `history_id` is a leg still recovering and parses to a value whose
    /// `history_id` is `None`.
    pub(crate) owner_lineage: Option<lineage::OwnerLineage>,
    /// I11: every lineage record present, by history_id. Read at load
    /// so the check does not re-list the store.
    pub(crate) lineage_records: BTreeMap<String, lineage::LineageRecord>,
    /// Record basenames under the lineage prefix that could not be parsed.
    /// Distinct from absent: an unreadable record is a different finding from
    /// a missing one, and collapsing them would let corruption read as a gap.
    pub(crate) unparsable_lineage_records: Vec<(String, String)>,
    /// I12: the serving-chain head, as (entry basename, entry).
    ///
    /// `None` means NO CHAIN, which is name-identity resolution (MSF-SPEC 3.9)
    /// and the normal state of a dataset nobody has promoted. It is not a
    /// finding, and I12 says so rather than staying silent, because a check
    /// that reports nothing on the common case teaches a reader to skip it.
    pub(crate) serving_head: Option<(String, serving::ServingEntry)>,
    /// How many objects sit under the serving prefix. Carried so a chain that
    /// exists but yields no readable head can say how much it looked at.
    pub(crate) serving_objects: usize,
    /// Entry basenames that are not `{epoch:020}-{seq:010}`, or whose body
    /// would not parse. An unreadable chain is not an absent one, and only an
    /// absent one licenses name-identity resolution.
    pub(crate) unparsable_serving_entries: Vec<(String, String)>,
    /// Whether the head entry's `prefix` has any objects under it.
    /// `None` when there is no head to check.
    pub(crate) served_prefix_populated: Option<bool>,
    /// MSF-SPEC 3.10 / I14: every component member read, by key, with what its
    /// digest footer concluded.
    pub(crate) member_digests: Vec<(String, digest::DigestVerdict)>,
    pub(crate) objects_read: usize,
}

/// One referenced artifact and what the check could establish about it.
pub(crate) struct ReferencedArtifact {
    pub(crate) key: String,
    /// Where the reference came from, for a finding a human can act on.
    pub(crate) source: &'static str,
    pub(crate) present: bool,
    /// `Some(true)` verified, `Some(false)` mismatch, `None` no hash recorded.
    pub(crate) hash_ok: Option<bool>,
}

pub(crate) struct LoadedIndex {
    pub(crate) name: String,
    pub(crate) manifest: Option<manifest::Manifest>,
    pub(crate) present_blobs: BTreeSet<String>,
    pub(crate) parsed: Vec<partition::PartitionBlob>,
    /// Blobs that failed to parse, by basename and reason.
    pub(crate) unparsable: Vec<(String, String)>,
}

/// which metadata root does a READER resolve for this dataset?
///
/// `latest/` when there is no commit chain, which is every dataset before
/// the gen/ metadata move's cutover. Otherwise the chain's head, ordered by `(epoch, seq)`
/// because a deposed writer's higher seq under a stale epoch must lose.
///
/// A chain that is PRESENT and cannot be resolved is an Err, never a fallback
/// to `latest/`. Falling back would validate a different dataset than the one a
/// reader sees and report Pass on it, which is a worse answer than refusing.
async fn resolve_validation_root(ds: &Dataset) -> Result<generation::ValidationRoot> {
    let names = ds.list(&ds.commit_chain_prefix()).await.unwrap_or_default();
    if names.is_empty() {
        return Ok(generation::ValidationRoot::Latest);
    }
    let mut head: Option<((u64, u64), String)> = None;
    let mut unparsable: Vec<String> = Vec::new();
    for name in &names {
        match generation::chain_entry_coord(name) {
            Some(coord) => {
                if head.as_ref().is_none_or(|(best, _)| coord > *best) {
                    head = Some((coord, name.clone()));
                }
            }
            None => unparsable.push(name.clone()),
        }
    }
    let Some(((epoch, seq), name)) = head else {
        bail!(
            "the commit chain has {} entr(ies) and none parses as a coordinate ({:?}); \
             this reader cannot tell WHICH generation is live, and validating latest/ \
             instead would report on a dataset no reader sees",
            names.len(),
            unparsable
        );
    };
    let key = format!("{}/{}", ds.commit_chain_prefix(), name);
    let bytes = ds.get(&key).await?;
    let Some(gen_id) = generation::commit_generation(&bytes) else {
        bail!(
            "the chain head {name} does not name a generation; the dataset says which \
             generation is live and this reader could not read it"
        );
    };
    Ok(generation::ValidationRoot::Generation { gen_id, epoch, seq })
}

/// The generation a reader resolves for `ds` (None: `latest/`). Shared with
/// `homes`, which must read the same metadata root `fsck` validates.
pub async fn live_generation(ds: &Dataset) -> Result<Option<String>> {
    Ok(match resolve_validation_root(ds).await? {
        generation::ValidationRoot::Latest => None,
        generation::ValidationRoot::Generation { gen_id, .. } => Some(gen_id),
    })
}

pub(crate) async fn load(ds: &Dataset) -> Result<Loaded> {
    let root = resolve_validation_root(ds).await?;
    let gen_id = match &root {
        generation::ValidationRoot::Latest => None,
        generation::ValidationRoot::Generation { gen_id, .. } => Some(gen_id.as_str()),
    };
    // Metadata follows the resolved generation; blobs and `shard.bin` do not.
    let meta_root = ds.metadata_root(gen_id);
    let snap = ds.snapshot_prefix();
    let meta = match ds.get_if_present(&format!("{meta_root}/meta.json")).await? {
        Some(b) => Some(meta::parse(&b)?),
        None => None,
    };
    let shard_bin = ds.get_if_present(&format!("{snap}/shard.bin")).await?;

    // MSF-SPEC 3.10: every member is split into body and footer BEFORE its
    // format parser sees it, and the verdict is kept for I14. A body whose
    // digest fails is still parsed, so the other invariants keep reporting on
    // it rather than going quiet because one check fired.
    let mut member_digests: Vec<(String, digest::DigestVerdict)> = Vec::new();
    let mut indexes = Vec::new();
    // Index names come from the METADATA root: which indexes a generation
    // carries is a property of that generation, and the blob prefix may still
    // hold partitions for an index the live generation dropped.
    let index_names = ds
        .list(&format!("{meta_root}/indexes"))
        .await
        .unwrap_or_default();
    for name in index_names {
        // `manifest.bin`, which is what `ObjectStore::manifest_key` writes.
        // this read `manifest` with no extension, a path nothing in
        // shard-rs writes, and every test here passed because the fixture below
        // wrote the same wrong name. The fixture agreed with the reader and
        // neither agreed with production, so the crate whose whole claim is
        // "read a .mvs prefix without us" could not find a real manifest.
        let mpath = format!("{meta_root}/indexes/{name}/manifest.bin");
        let manifest = match ds.get_if_present(&mpath).await? {
            Some(b) => {
                let opened = digest::open(&b);
                member_digests.push((mpath.clone(), opened.verdict));
                Some(manifest::parse(opened.body)?)
            }
            None => None,
        };
        let ppath = format!("{snap}/indexes/{name}/partitions");
        let present: BTreeSet<String> = ds
            .list(&ppath)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n.ends_with(".bin"))
            .collect();
        let mut parsed = Vec::new();
        let mut unparsable = Vec::new();
        for blob in &present {
            let key = format!("{ppath}/{blob}");
            match ds.get(&key).await {
                Ok(bytes) => {
                    let opened = digest::open(&bytes);
                    member_digests.push((key, opened.verdict));
                    match partition::parse(opened.body) {
                        Ok(p) => parsed.push(p),
                        Err(e) => unparsable.push((blob.clone(), e.to_string())),
                    }
                }
                Err(e) => unparsable.push((blob.clone(), e.to_string())),
            }
        }
        indexes.push(LoadedIndex {
            name,
            manifest,
            present_blobs: present,
            parsed,
            unparsable,
        });
    }

    // MSF-SPEC 3.10 / I14: the members no other invariant parses. Their bytes
    // are read only to check the footer. The keyword and namespace indexes
    // follow the resolved generation (they are copied into it); the payload
    // base is a shared blob under `latest/`.
    for key in [
        format!("{meta_root}/namespace_index.bin"),
        format!("{meta_root}/keyword_indexes.bin"),
        format!("{snap}/payloads.bin"),
    ] {
        if let Some(b) = ds.get_if_present(&key).await? {
            member_digests.push((key, digest::open(&b).verdict));
        }
    }

    let walp = ds.wal_prefix();
    // ONE listing for all three facts. Listing the prefix a second time per
    // fact would give the checks different views of one dataset, and a
    // disagreement between them is then indistinguishable from a finding.
    let wal_names = ds.list(&walp).await.unwrap_or_default();
    let mut wal_segments: Vec<u64> = wal_names
        .iter()
        .filter_map(|n| wal::segment_from_seq(n))
        .collect();
    wal_segments.sort_unstable();
    let wal_sidecars: BTreeMap<u64, u64> = wal_names
        .iter()
        .filter_map(|n| wal::abut_sidecar_from_to(n))
        .collect();
    let abutment_ready = wal_names.iter().any(|n| n == "abutment.ready");
    let highwater = match ds.get_if_present(&format!("{walp}/highwater.json")).await? {
        Some(b) => Some(wal::parse_highwater(&b)?.highwater),
        None => None,
    };
    // the PITR replay floor, from two listings and no object reads.
    // A name that parses as neither a generation nor a chain entry makes the
    // floor UNREADABLE rather than being skipped: skipping would RAISE the
    // floor, and a raised floor makes I5 assert coverage over a shorter span
    // than PITR actually needs, which is the direction that passes wrongly.
    let mut floor_seq: Option<u64> = None;
    let mut floor_unreadable = false;
    for (prefix, parse) in [
        (
            ds.generation_prefix(),
            generation::generation_id_seq as fn(&str) -> Option<u64>,
        ),
        (ds.commit_chain_prefix(), generation::chain_entry_seq),
    ] {
        // `Dataset::list` already yields BASENAMES with the prefix's own entry
        // filtered out by path, so a name here is a real child.
        for name in ds.list(&prefix).await.unwrap_or_default() {
            match parse(&name) {
                Some(seq) => floor_seq = Some(floor_seq.map_or(seq, |o: u64| o.min(seq))),
                None => floor_unreadable = true,
            }
        }
    }
    let replay_floor = if floor_unreadable {
        generation::ReplayFloor::Unreadable
    } else {
        match floor_seq {
            Some(s) => generation::ReplayFloor::Oldest(s),
            None => generation::ReplayFloor::Absent,
        }
    };

    let leader = match ds.get_if_present(&ds.leader_key()).await? {
        Some(b) => Some(wal::parse_leader(&b)?),
        None => None,
    };

    // I10 — resolve every artifact the tree references.
    //
    // Reference sources today: the payload chain in meta.json (by key, no hash)
    // and `referenced_artifacts` (key + sha256, the § 4b I9 shape that pitr-16
    // will emit and nothing writes yet). The manifest -> partition_files edge is
    // already covered by I3 and is not duplicated here.
    let mut referenced = Vec::new();
    if let Some(m) = &meta {
        let snap_root = snap.trim_end_matches("/latest").to_string();
        for (src, refs) in [
            ("meta.payload_chain", m.payload_chain_refs()),
            ("meta.referenced_artifacts", m.referenced_artifacts()),
        ] {
            for r in refs {
                // Chain keys are stored relative to the shard prefix.
                let key = if r.key.starts_with("snapshots/") {
                    r.key.clone()
                } else {
                    format!("{snap_root}/{}", r.key.trim_start_matches('/'))
                };
                let bytes = ds.get_if_present(&key).await.ok().flatten();
                let present = bytes.is_some();
                // Payload delta segments are § 3.10 members too.
                if src == "meta.payload_chain" {
                    if let Some(b) = &bytes {
                        member_digests.push((key.clone(), digest::open(b).verdict));
                    }
                }
                let hash_ok = match (&r.sha256, &bytes) {
                    (Some(expected), Some(b)) => {
                        use sha2::{Digest, Sha256};
                        let mut h = Sha256::new();
                        h.update(b);
                        let got = format!("{:x}", h.finalize());
                        let expected = expected.trim_start_matches("sha256:");
                        Some(got == expected)
                    }
                    // No hash recorded: existence is checkable, integrity is
                    // not, and reporting that as verified would be the exact
                    // conflation this crate's three-valued discipline forbids.
                    _ => None,
                };
                referenced.push(ReferencedArtifact {
                    key,
                    source: src,
                    present,
                    hash_ok,
                });
            }
        }
    }

    // I10 — THE ARTIFACTS A CONTROL OP NAMES, which no manifest walk
    // can reach.
    //
    // `SetCodebook` names its codebook by content hash (MSF-SPEC 3.8) and the
    // codebook appears in no manifest and no meta. So a validator whose root set
    // stops at `meta` reports a healthy tree while the artifact a retained
    // restore point needs is unprotected, and the failure surfaces later as a
    // restore that replays cleanly and then cannot serve.
    //
    // shard-rs's janitor already reaches these (fca47381f1). This is the
    // STANDALONE validator, which is the one CI and customers run and the one
    // that answers when the shard itself is the suspect.
    //
    // COST, stated rather than hidden: this decodes every shipped segment, and
    // the WAL can be far larger than the snapshot. It is the only way to see a
    // reference that exists solely inside an entry, and `wal_bytes_scanned` is
    // reported so an operator can see what the answer cost.
    let mut wal_bytes_scanned = 0usize;
    let mut malformed_artifact_refs: Vec<(u64, String)> = Vec::new();
    let mut undecodable_wal_segments: Vec<(String, String)> = Vec::new();
    for from in &wal_segments {
        let name = format!("{from:010}.wal");
        let Some(bytes) = ds.get_if_present(&format!("{walp}/{name}")).await? else {
            continue;
        };
        wal_bytes_scanned += bytes.len();
        let seg = match wal_entry::parse_segment(&bytes) {
            Ok(seg) => seg,
            // AN UNDECODABLE SEGMENT IS NOT AN EMPTY ONE. Treating it as empty
            // would drop every reference it held from the root set, so I10 would
            // report a clean bill of health for a graph it could not read.
            Err(e) => {
                undecodable_wal_segments.push((name, format!("{e:#}")));
                continue;
            }
        };
        for e in seg.entries {
            for bad in e.malformed_artifact_refs {
                malformed_artifact_refs.push((e.seq, bad));
            }
            for hex in e.artifact_refs {
                let key = ds.artifact_key(&hex);
                let bytes = ds.get_if_present(&key).await.ok().flatten();
                let present = bytes.is_some();
                // 3.8: verification is sha256(object) == key == reference, one
                // rule with no envelope. A present artifact whose bytes do not
                // hash to their own key is worse than an absent one, because it
                // restores without complaint.
                let hash_ok = bytes.as_ref().map(|b| {
                    use sha2::{Digest, Sha256};
                    format!("{:x}", Sha256::digest(b)) == hex
                });
                referenced.push(ReferencedArtifact {
                    key,
                    source: "wal.control_op",
                    present,
                    hash_ok,
                });
            }
        }
    }

    // I11 — the live lineage and every record present.
    //
    // Read here rather than in the check, for the same reason I5's replay
    // floor is: a validator that re-lists the store per check gives two checks
    // different views of one dataset, and a disagreement between them is then
    // indistinguishable from a real finding.
    let owner_lineage = match ds.get_if_present(&ds.wal_owner_key()).await? {
        Some(b) => Some(lineage::parse_owner(&b)?),
        None => None,
    };
    let mut lineage_records: BTreeMap<String, lineage::LineageRecord> = BTreeMap::new();
    let mut unparsable_lineage_records: Vec<(String, String)> = Vec::new();
    // A missing prefix is an empty set, never an error: a dataset that has
    // never minted under this code has no records and that is I11's finding to
    // make, not the loader's.
    let lineage_names = ds.list(&ds.lineage_prefix()).await.unwrap_or_default();
    for name in &lineage_names {
        let Some(history_id) = name.strip_suffix(".json") else {
            unparsable_lineage_records.push((name.clone(), "not a .json record".to_string()));
            continue;
        };
        match ds.get_if_present(&ds.lineage_record_key(history_id)).await {
            Ok(Some(bytes)) => match lineage::parse(&bytes) {
                Ok(rec) => {
                    lineage_records.insert(history_id.to_string(), rec);
                }
                Err(e) => unparsable_lineage_records.push((name.clone(), e.to_string())),
            },
            // Listed and then unreadable is corruption, not absence.
            Ok(None) => unparsable_lineage_records
                .push((name.clone(), "listed but absent on read".to_string())),
            Err(e) => unparsable_lineage_records.push((name.clone(), e.to_string())),
        }
    }

    // I12 — the serving chain (MSF-SPEC 3.9).
    //
    // Read at load beside the lineage records, for the reason stated above: two
    // checks reading the store separately get two views of one dataset, and a
    // disagreement between them is then indistinguishable from a finding.
    let serving_names = ds
        .list(&ds.serving_chain_prefix())
        .await
        .unwrap_or_default();
    let serving_objects = serving_names.len();
    let mut unparsable_serving_entries: Vec<(String, String)> = Vec::new();
    let mut coords: Vec<(serving::ServingCoord, String)> = Vec::new();
    for name in &serving_names {
        match serving::ServingCoord::parse(name) {
            Some(c) => coords.push((c, name.clone())),
            None => unparsable_serving_entries.push((
                name.clone(),
                "not a {epoch:020}-{seq:010} entry name".to_string(),
            )),
        }
    }
    coords.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut serving_head: Option<(String, serving::ServingEntry)> = None;
    if let Some((_, head_name)) = coords.last() {
        match ds.get_if_present(&ds.serving_entry_key(head_name)).await {
            Ok(Some(bytes)) => match serving::parse(&bytes) {
                Ok(e) => serving_head = Some((head_name.clone(), e)),
                Err(e) => unparsable_serving_entries.push((head_name.clone(), e.to_string())),
            },
            // Listed and then absent on read is corruption, not absence.
            Ok(None) => unparsable_serving_entries
                .push((head_name.clone(), "listed but absent on read".to_string())),
            Err(e) => unparsable_serving_entries.push((head_name.clone(), e.to_string())),
        }
    }
    // Does the prefix the head names hold anything at all? This is the cheapest
    // honest form of 3.9's "the head's prefix exists and resolves": a listing,
    // no decode. A prefix that lists EMPTY is the worst finding in this
    // document, because the namespace serves nothing.
    let served_prefix_populated = match &serving_head {
        None => None,
        Some((_, e)) if e.prefix.is_empty() => Some(false),
        Some((_, e)) => Some(
            !ds.list(&ds.served_prefix(&e.prefix))
                .await
                .unwrap_or_default()
                .is_empty(),
        ),
    };

    let objects_read = meta.is_some() as usize
        + shard_bin.is_some() as usize
        + highwater.is_some() as usize
        + leader.is_some() as usize
        + owner_lineage.is_some() as usize
        + lineage_records.len()
        + wal_segments.len()
        + indexes
            .iter()
            .map(|i| i.manifest.is_some() as usize + i.present_blobs.len())
            .sum::<usize>();

    Ok(Loaded {
        meta,
        indexes,
        shard_bin,
        wal_segments,
        wal_sidecars,
        abutment_ready,
        highwater,
        replay_floor,
        leader,
        referenced,
        wal_bytes_scanned,
        malformed_artifact_refs,
        undecodable_wal_segments,
        root,
        owner_lineage,
        lineage_records,
        unparsable_lineage_records,
        serving_head,
        serving_objects,
        unparsable_serving_entries,
        served_prefix_populated,
        member_digests,
        objects_read,
    })
}

/// Run I1 through I12. `now_epoch` is injected so I8 is deterministic in tests.
pub async fn run(ds: &Dataset, now_epoch: u64, leader_ttl_secs: u64) -> Result<Report> {
    let l = load(ds).await?;
    let mut r = Report {
        namespace_id: ds.namespace_id.clone(),
        shard_id: ds.shard_id.clone(),
        validated_root: l.root.label(),
        findings: Vec::new(),
        objects_read: l.objects_read,
    };

    check_i1(&l, &mut r);
    check_i2(&l, &mut r);
    check_i3(&l, &mut r);
    check_i4(&l, &mut r);
    check_i5(&l, &mut r);
    check_i6(&l, &mut r);
    check_i7(&l, &mut r);
    check_i8(&l, &mut r, now_epoch, leader_ttl_secs);
    check_i10(&l, &mut r);
    check_i11(&l, &mut r);
    check_i12(&l, &mut r);
    check_i14(&l, &mut r);
    check_i15(&l, &mut r);
    let (verdict, detail) = crate::immutable::check_i16(ds).await;
    r.push("I16", verdict, detail);
    Ok(r)
}

/// I15 SINGLE HOME (GE1-11). Every live point id of an index has exactly one
/// live row across the partitions its manifest names, and no live point exists
/// only in a blob the manifest does not name.
///
/// Two failures this catches that I1 to I3 pass: a point live in several
/// manifest partitions (a re-upsert whose old home never re-exported, or a
/// split parent carried forward beside its children), which search can return
/// more than once and a delete can leave behind; and a point whose only bytes
/// are in an orphan blob, which no shard loads, so it is gone from search while
/// still recoverable from the bytes. Measured on ns_374769a91a's text index on
/// 2026-10-05: 14,289 of 18,698 points multi-homed, 9 orphan-only.
fn check_i15(l: &Loaded, r: &mut Report) {
    if l.indexes.is_empty() {
        r.push("I15", Verdict::CouldNotMeasure, "no dense indexes present");
        return;
    }
    let mut problems = Vec::new();
    let mut unverifiable = Vec::new();
    let mut points_checked = 0usize;
    for idx in &l.indexes {
        let declared: Option<BTreeSet<u32>> = idx.manifest.as_ref().and_then(|m| {
            m.header.partition_files.as_ref().map(|files| {
                files
                    .iter()
                    .filter_map(|f| f.strip_suffix(".bin").and_then(|n| n.parse().ok()))
                    .collect()
            })
        });
        let Some(declared) = declared else {
            unverifiable.push(format!("{}: no manifest partition_files", idx.name));
            continue;
        };
        if !idx.unparsable.is_empty() {
            unverifiable.push(format!(
                "{}: {} blob(s) unparsable, so homes are unknown",
                idx.name,
                idx.unparsable.len()
            ));
            continue;
        }
        let parts: Vec<(u32, Vec<String>)> = idx
            .parsed
            .iter()
            .map(|p| (p.partition_id, crate::homes::live_ids(p)))
            .collect();
        let t = crate::homes::tally(&declared, &parts);
        points_checked += t.points;
        let multi = &t.multi;
        let orphan_only = &t.orphan_only;
        if !multi.is_empty() {
            let rows: usize = multi.iter().map(|(_, v)| v.len()).sum();
            let examples: Vec<String> = multi
                .iter()
                .take(3)
                .map(|(id, v)| format!("{id} in {v:?}"))
                .collect();
            problems.push(format!(
                "{}: {} of {} live point(s) have more than one live row ({rows} rows), e.g. {}",
                idx.name,
                multi.len(),
                t.points,
                examples.join(", ")
            ));
        }
        if !orphan_only.is_empty() {
            let examples: Vec<String> = orphan_only
                .iter()
                .take(3)
                .map(|(id, v)| format!("{id} in {v:?}"))
                .collect();
            problems.push(format!(
                "{}: {} point(s) are live only in blobs the manifest does not name \
                 (unsearchable, bytes recoverable), e.g. {}",
                idx.name,
                orphan_only.len(),
                examples.join(", ")
            ));
        }
    }
    if !problems.is_empty() {
        r.push("I15", Verdict::Fail, problems.join("; "));
    } else if !unverifiable.is_empty() {
        r.push("I15", Verdict::CouldNotMeasure, unverifiable.join("; "));
    } else {
        r.push(
            "I15",
            Verdict::Pass,
            format!(
                "{points_checked} live point(s) across {} index(es) each have one home",
                l.indexes.len()
            ),
        );
    }
}

/// I14 MEMBER DIGESTS (MSF-SPEC 3.10). Every component member that carries a
/// digest footer hashes to it.
///
/// FAIL on any mismatch or any footer this reader cannot check, naming every
/// such member rather than the first. PASS when no member fails and at least
/// one verified; members without a footer are counted in the detail, because
/// a tree mid-transition legitimately mixes footed and unfooted members (a
/// partition blob is rewritten only when it changes). COULD NOT MEASURE when no
/// member carries a footer at all: that tree predates § 3.10 or was written
/// with the switch off, and calling it verified would be the conflation this
/// crate exists to refuse.
fn check_i14(l: &Loaded, r: &mut Report) {
    if l.member_digests.is_empty() {
        r.push(
            "I14",
            Verdict::CouldNotMeasure,
            "no component members present to check",
        );
        return;
    }
    let mut verified = 0usize;
    let mut absent = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for (key, v) in &l.member_digests {
        match v {
            digest::DigestVerdict::Verified => verified += 1,
            digest::DigestVerdict::Absent => absent += 1,
            digest::DigestVerdict::Mismatch { recorded, computed } => failures.push(format!(
                "{key}: footer records xxh3-64 {recorded:016x}, body hashes to {computed:016x}"
            )),
            digest::DigestVerdict::Unsupported { version, algo } => failures.push(format!(
                "{key}: footer version {version} algorithm {algo} is not one this reader checks"
            )),
        }
    }
    let total = l.member_digests.len();
    if !failures.is_empty() {
        r.push(
            "I14",
            Verdict::Fail,
            format!(
                "{} of {total} member(s) fail their digest: {}",
                failures.len(),
                failures.join("; ")
            ),
        );
    } else if verified == 0 {
        r.push(
            "I14",
            Verdict::CouldNotMeasure,
            format!(
                "none of {total} member(s) carries a digest footer (written before \
                 MSF-SPEC 3.10 or with the writer's switch off); their bytes are unverified"
            ),
        );
    } else {
        r.push(
            "I14",
            Verdict::Pass,
            format!(
                "{verified} of {total} member(s) verified; {absent} carry no footer and are unverified"
            ),
        );
    }
}

/// I1 PAIRING. Physical rows equal live point ids (ids minus deleted). Ids
/// without a matching row are unsearchable while remaining countable
///, which is the worst failure mode a corpus has: the count
/// says the data is there and no query can reach it.
fn check_i1(l: &Loaded, r: &mut Report) {
    let mut checked = 0usize;
    let mut bad = Vec::new();
    let mut unparsable = 0usize;
    for idx in &l.indexes {
        unparsable += idx.unparsable.len();
        for p in &idx.parsed {
            checked += 1;
            // A blob carrying neither vectors nor codes has no physical rows to
            // pair against its ids. Every id in it is unsearchable.
            if !p.has_raw_vectors && !p.has_pq_codes && !p.has_rabitq && p.live_rows() > 0 {
                bad.push(format!(
                    "{}/{:06} declares {} live ids and carries no vectors, PQ codes or RaBitQ",
                    idx.name,
                    p.partition_id,
                    p.live_rows()
                ));
            }
            // Deleted offsets must address rows that exist.
            if let Some(off) = p
                .deleted_rows
                .iter()
                .find(|o| **o as usize >= p.point_ids.len())
            {
                bad.push(format!(
                    "{}/{:06} marks row {off} deleted but holds only {} ids",
                    idx.name,
                    p.partition_id,
                    p.point_ids.len()
                ));
            }
        }
    }
    if checked == 0 && unparsable == 0 {
        r.push(
            "I1",
            Verdict::CouldNotMeasure,
            "no partition blobs to check",
        );
    } else if !bad.is_empty() {
        r.push(
            "I1",
            Verdict::Fail,
            format!("{} unpaired partition(s): {}", bad.len(), bad.join("; ")),
        );
    } else if unparsable > 0 {
        r.push(
            "I1",
            Verdict::CouldNotMeasure,
            format!("{checked} blob(s) paired; {unparsable} could not be parsed, so their pairing is unknown"),
        );
    } else {
        r.push("I1", Verdict::Pass, format!("{checked} blob(s) paired"));
    }
}

/// I2 PARTS-SUM. Live rows across partitions against the payload store's point
/// count, within a band.
///
/// SCOPE, stated rather than implied: the count comes from `meta.json`, not from
/// parsing `payloads.bin`, whose encoding MSF-SPEC § 7 open item 1 has not
/// pinned. So this compares the index side against the DECLARED count. A meta
/// that lies agrees with itself here, and catching that needs the payload
/// format pinned first.
fn check_i2(l: &Loaded, r: &mut Report) {
    let Some(m) = &l.meta else {
        r.push(
            "I2",
            Verdict::CouldNotMeasure,
            format!("no meta.json under {}", l.root.label()),
        );
        return;
    };
    let any_unparsable = l.indexes.iter().any(|i| !i.unparsable.is_empty());
    let total: usize = l
        .indexes
        .iter()
        .flat_map(|i| i.parsed.iter())
        .map(|p| p.live_rows())
        .sum();
    if l.indexes.is_empty() {
        r.push("I2", Verdict::CouldNotMeasure, "no dense indexes present");
        return;
    }
    if any_unparsable {
        r.push(
            "I2",
            Verdict::CouldNotMeasure,
            "some blobs did not parse, so the live-row sum is a floor rather than a total",
        );
        return;
    }
    // Multi-vector namespaces legitimately hold several rows per point, so the
    // rule § 4 states is for the SINGLE-vector case. Above the declared count is
    // reported rather than failed; below it means points with no row.
    if (total as u64) < m.point_count {
        r.push(
            "I2",
            Verdict::Fail,
            format!(
                "{total} live rows across partitions against meta point_count {} — {} point(s) have no row",
                m.point_count,
                m.point_count - total as u64
            ),
        );
    } else {
        r.push(
            "I2",
            Verdict::Pass,
            format!(
                "{total} live rows against meta point_count {} (at or above; a multi-vector namespace holds several rows per point)",
                m.point_count
            ),
        );
    }
}

/// I3 MANIFEST HONESTY. Every name in `partition_files` has a blob, and every
/// blob is named in `partition_files` (the phantom-row class phantom class, the never-exported-children class
/// never-exported-children class). A manifest without `partition_files` is
/// UNVERIFIABLE, never "declares nothing" (§ 3.3).
fn check_i3(l: &Loaded, r: &mut Report) {
    if l.indexes.is_empty() {
        r.push("I3", Verdict::CouldNotMeasure, "no dense indexes present");
        return;
    }
    let mut problems = Vec::new();
    let mut unverifiable = Vec::new();
    for idx in &l.indexes {
        let Some(man) = &idx.manifest else {
            unverifiable.push(format!("{}: no manifest object", idx.name));
            continue;
        };
        let Some(declared) = &man.header.partition_files else {
            unverifiable.push(format!(
                "{}: manifest declares no partition_files, so a filename diff cannot run",
                idx.name
            ));
            continue;
        };
        let declared_set: BTreeSet<String> = declared.iter().cloned().collect();
        let phantom: Vec<&String> = declared_set.difference(&idx.present_blobs).collect();
        let orphan: Vec<&String> = idx.present_blobs.difference(&declared_set).collect();
        if !phantom.is_empty() {
            problems.push(format!(
                "{}: manifest names {} blob(s) that do not exist ({:?})",
                idx.name,
                phantom.len(),
                phantom
            ));
        }
        if !orphan.is_empty() {
            problems.push(format!(
                "{}: {} blob(s) exist that the manifest does not name ({:?})",
                idx.name,
                orphan.len(),
                orphan
            ));
        }
        if let Some(pc) = man.header.partition_count {
            if pc != declared_set.len() as u64 {
                problems.push(format!(
                    "{}: partition_count {pc} against {} names in partition_files",
                    idx.name,
                    declared_set.len()
                ));
            }
        }
    }
    if !problems.is_empty() {
        r.push("I3", Verdict::Fail, problems.join("; "));
    } else if !unverifiable.is_empty() {
        r.push("I3", Verdict::CouldNotMeasure, unverifiable.join("; "));
    } else {
        r.push(
            "I3",
            Verdict::Pass,
            format!(
                "{} index manifest(s) agree with the blobs present",
                l.indexes.len()
            ),
        );
    }
}

/// I4 FRONTIER MONOTONICITY. `last_compacted_seq` never exceeds the shipped
/// highwater (the forged-marker rule forged-marker rule: a stamp too low re-replays, a stamp
/// too high LOSES WRITES).
fn check_i4(l: &Loaded, r: &mut Report) {
    let (Some(m), Some(hw)) = (&l.meta, l.highwater) else {
        r.push(
            "I4",
            Verdict::CouldNotMeasure,
            "needs both meta.json and the WAL highwater marker",
        );
        return;
    };
    let lcs = m.last_compacted_seq();
    if lcs > hw {
        r.push(
            "I4",
            Verdict::Fail,
            format!(
                "last_compacted_seq {lcs} exceeds shipped highwater {hw} by {} — replay would start above the shipped WAL and every write in the gap is lost",
                lcs - hw
            ),
        );
    } else {
        r.push(
            "I4",
            Verdict::Pass,
            format!("last_compacted_seq {lcs} at or below highwater {hw}"),
        );
    }
}

/// I5 WAL CONTIGUITY, PARTIAL BY CONSTRUCTION.
///
/// The invariant is that shipped segments cover `last_compacted_seq` forward to
/// the highwater with no gaps. Object names carry each segment's FROM seq and no
/// segment's TO seq, so a gap between one segment's end and the next one's start
/// is invisible from the listing. Closing it needs the WAL entry encoding, which
/// § 7 open item 3 leaves unpinned and explicitly allows v1 to defer.
///
/// This checks the ENDPOINTS, which names are enough for, and reports the
/// interior as unmeasured. It deliberately does not report a pass: an endpoint
/// check that rendered as I5 would answer a question it never asked, on the
/// invariant whose failure mode (the dead-lineage incident dead lineage) is that every later
/// segment is unreplayable.
fn check_i5(l: &Loaded, r: &mut Report) {
    let Some(m) = &l.meta else {
        r.push(
            "I5",
            Verdict::CouldNotMeasure,
            format!(
                "no meta.json under {}, so no replay floor to cover from",
                l.root.label()
            ),
        );
        return;
    };
    // under PITR the replay floor is not `last_compacted_seq`. Restore
    // starts from the OLDEST RETAINED GENERATION and rolls forward, so coverage
    // must hold from that seq. Anchoring at `last_compacted_seq` alone asserts
    // coverage over a SHORTER span than the contract needs, which is how a hole
    // above the oldest generation passes today: serving is unaffected, so
    // nothing notices.
    let compacted = m.last_compacted_seq();
    let (lcs, anchor) = match l.replay_floor {
        generation::ReplayFloor::Unreadable => {
            r.push(
                "I5",
                Verdict::CouldNotMeasure,
                "the generation prefixes hold a name this reader cannot parse as a generation \
                 or a chain entry, so the PITR replay floor is unknown. Anchoring at \
                 last_compacted_seq instead would check a SHORTER span than the contract \
                 needs and could report a pass over a hole",
            );
            return;
        }
        generation::ReplayFloor::Absent => (compacted, "last_compacted_seq (no generations)"),
        generation::ReplayFloor::Oldest(g) => {
            if g < compacted {
                (g, "the oldest retained generation")
            } else {
                (
                    compacted,
                    "last_compacted_seq (older than every generation)",
                )
            }
        }
    };
    let Some(hw) = l.highwater else {
        r.push(
            "I5",
            Verdict::CouldNotMeasure,
            "no highwater marker, so no coverage endpoint",
        );
        return;
    };
    if lcs >= hw {
        r.push(
            "I5",
            Verdict::Pass,
            format!("replay floor {lcs} (from {anchor}) is at or above the highwater {hw}: nothing to replay, so no span to cover"),
        );
        return;
    }
    if l.wal_segments.is_empty() {
        r.push(
            "I5",
            Verdict::Fail,
            format!(
                "replay must cover {lcs}..{hw} (floor from {anchor}) and NO shipped segments exist"
            ),
        );
        return;
    }
    let first = *l.wal_segments.first().unwrap();
    let last = *l.wal_segments.last().unwrap();
    if first > lcs.saturating_add(1) {
        r.push(
            "I5",
            Verdict::Fail,
            format!(
                "oldest shipped segment starts at {first}, above the replay floor {lcs} (from {anchor}): the span {lcs}..{first} has no segment and every later one is unreplayable"
            ),
        );
        return;
    }
    check_i5_interior(l, r, lcs, hw, anchor, first, last);
}

/// I5 INTERIOR (the abutment sidecar change, MSF-SPEC 3.5.1). Do consecutive segments ABUT?
///
/// This is the half that was unmeasurable until the sidecar existed. A segment
/// name carries its `from_seq` and not its `to_seq`, so a hole INSIDE the
/// covered range was invisible from names while both endpoints looked correct.
/// The `.abut` sidecar puts the `to_seq` in a sibling's NAME, so the check is
/// one listing and no downloads, and this crate stays dependency-free.
///
/// WHAT EACH ANSWER MEANS, because the transition is the subtle part:
///
///   - `abutment.ready` ABSENT and sidecars missing: UNMEASURED. The one-time
///     backfill has not finished here, and reporting a finding would page an
///     operator for a migration that is running normally.
///   - `abutment.ready` PRESENT and a sidecar missing: FAIL. Readiness is the
///     assertion that every segment has one, so an absence after it is either a
///     lost sidecar write or a segment the backfill never saw. Fail-closed by
///     design; the heal is a one-segment decode in shard-rs.
///   - a sidecar with NO segment: FAIL, always, ready or not. It asserts
///     abutment for history that no longer exists, which is what the janitor
///     pairing rule exists to prevent, and no backfill state makes it benign.
///
/// WHAT IT DOES NOT CLAIM. A sidecar asserts its `to_seq` by name; nothing here
/// re-derives it from bytes. So this verifies that the CLAIMS are mutually
/// consistent and cover the span, not that any individual claim is true. That
/// is the accepted price of the zero-dependency reader (MSF-SPEC 3.5.1's trust
/// boundary), and a suspected-wrong sidecar is settled by the shard-rs decode
/// tool rather than by anything in this file.
fn check_i5_interior(
    l: &Loaded,
    r: &mut Report,
    lcs: u64,
    hw: u64,
    anchor: &str,
    first: u64,
    last: u64,
) {
    // Inverse orphans first: they are a finding in every state, so establishing
    // them does not depend on the readiness question below.
    let segs: BTreeSet<u64> = l.wal_segments.iter().copied().collect();
    let orphans: Vec<u64> = l
        .wal_sidecars
        .keys()
        .copied()
        .filter(|f| !segs.contains(f))
        .collect();
    if !orphans.is_empty() {
        r.push(
            "I5",
            Verdict::Fail,
            format!(
                "{} abutment sidecar(s) name a segment that is not here (from_seq {}): each \
                 asserts abutment for history that no longer exists. The janitor deletes a \
                 sidecar in the same pass as its segment, so this is a pass that did not \
                 finish",
                orphans.len(),
                orphans
                    .iter()
                    .map(|f| f.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }

    let missing: Vec<u64> = l
        .wal_segments
        .iter()
        .copied()
        .filter(|f| !l.wal_sidecars.contains_key(f))
        .collect();
    if !missing.is_empty() {
        let verdict = if l.abutment_ready {
            Verdict::Fail
        } else {
            Verdict::CouldNotMeasure
        };
        r.push(
            "I5",
            verdict,
            if l.abutment_ready {
                format!(
                    "{} of {} shipped segment(s) have NO abutment sidecar although \
                     abutment.ready is stamped (from_seq {}): readiness asserts every segment \
                     has one, so the interior of this range is unverifiable and the claim that \
                     it was measured is false. Heal with a one-segment decode",
                    missing.len(),
                    l.wal_segments.len(),
                    missing
                        .iter()
                        .map(|f| f.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                format!(
                    "endpoints cover {lcs}..{hw} (floor from {anchor}; {} segments, \
                     {first}..{last}); the INTERIOR is unmeasured because {} segment(s) have no \
                     abutment sidecar and abutment.ready is not stamped, so the one-time \
                     backfill has not finished here. This is a migration in progress, not a hole",
                    l.wal_segments.len(),
                    missing.len()
                )
            },
        );
        return;
    }

    // Every segment has a sidecar. Now the actual question: do they abut?
    let mut breaks: Vec<String> = Vec::new();
    for pair in l.wal_segments.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let to = match l.wal_sidecars.get(&a) {
            Some(&t) => t,
            None => continue,
        };
        match to.checked_add(1) {
            Some(next) if next == b => {}
            Some(next) if next < b => breaks.push(format!(
                "segment {a} ends at {to} and the next starts at {b}: seqs {}..{} are in NO \
                 shipped segment",
                next,
                b.saturating_sub(1)
            )),
            _ => breaks.push(format!(
                "segment {a} claims to end at {to}, at or past the start of the next segment \
                 {b}: the two OVERLAP, so one of the two claims is wrong"
            )),
        }
    }
    // The tail: the newest shipped segment must reach the highwater, which is
    // written from a sealed segment's own to_seq. Below it, the highwater claims
    // entries that no shipped object holds, and a restore from object storage
    // alone cannot reach them. ABOVE it is not reported: the highwater is
    // written AFTER the segment, so a value briefly behind shipped history is
    // the ordinary crash window rather than a defect.
    if let Some(&tail) = l.wal_sidecars.get(&last) {
        if tail < hw {
            breaks.push(format!(
                "the newest shipped segment {last} ends at {tail} while the highwater is {hw}: \
                 seqs {}..{hw} are recorded as durable and are in no shipped segment",
                tail.saturating_add(1)
            ));
        }
    }

    if breaks.is_empty() {
        r.push(
            "I5",
            Verdict::Pass,
            format!(
                "{} shipped segment(s) ABUT with no interior gap and cover {lcs}..{hw} (floor \
                 from {anchor}, {first}..{last}). Checked from sidecar NAMES, so this verifies \
                 the claims are consistent rather than that each is true",
                l.wal_segments.len()
            ),
        );
    } else {
        r.push(
            "I5",
            Verdict::Fail,
            format!(
                "{} interior break(s) in shipped WAL coverage: {}",
                breaks.len(),
                breaks.join("; ")
            ),
        );
    }
}

/// I6 CHECKSUM. shard.bin's inline trailer verifies when present.
fn check_i6(l: &Loaded, r: &mut Report) {
    let Some(bytes) = &l.shard_bin else {
        r.push(
            "I6",
            Verdict::CouldNotMeasure,
            "no shard.bin (serverless mode writes none, and restores from components)",
        );
        return;
    };
    match shardbin::verify(bytes) {
        Ok(shardbin::ChecksumVerdict::Verified) => {
            r.push("I6", Verdict::Pass, "shard.bin checksum trailer verifies")
        }
        Ok(shardbin::ChecksumVerdict::Mismatch) => r.push(
            "I6",
            Verdict::Fail,
            "shard.bin checksum trailer does NOT match its contents",
        ),
        Ok(shardbin::ChecksumVerdict::Absent) => r.push(
            "I6",
            Verdict::CouldNotMeasure,
            "shard.bin carries no checksum trailer (pre-version-2 image), so its integrity is unverified rather than confirmed",
        ),
        Err(e) => r.push("I6", Verdict::Fail, format!("shard.bin is unreadable: {e}")),
    }
}

/// I7 FORMAT IDENTITY. `meta.json.format` is a known value; unknown values
/// refuse loudly (§ 1: readers MUST refuse a format they do not recognise).
fn check_i7(l: &Loaded, r: &mut Report) {
    let Some(m) = &l.meta else {
        r.push(
            "I7",
            Verdict::CouldNotMeasure,
            format!(
                "no meta.json under {} to read a format from",
                l.root.label()
            ),
        );
        return;
    };
    if m.format.is_empty() {
        r.push(
            "I7",
            Verdict::Fail,
            "meta.json declares no format; MSF v1 requires the identity to be present",
        );
    } else if !m.format_is_known() {
        r.push(
            "I7",
            Verdict::Fail,
            format!(
                "meta.json declares format {:?}, which this reader does not implement; refusing rather than guessing a layout",
                m.format
            ),
        );
    } else {
        r.push("I7", Verdict::Pass, format!("format {:?}", m.format));
    }
}

/// I8 LEADER FRESHNESS. leader.json parses and its epoch is within TTL, or the
/// dataset is explicitly leaderless.
fn check_i8(l: &Loaded, r: &mut Report, now_epoch: u64, ttl: u64) {
    let Some(leader) = &l.leader else {
        r.push(
            "I8",
            Verdict::CouldNotMeasure,
            "no leader.json: leaderless, or a writer that has never renewed",
        );
        return;
    };
    let age = now_epoch.saturating_sub(leader.promoted_at_epoch);
    if age > ttl {
        r.push(
            "I8",
            Verdict::Fail,
            format!(
                "leader lease is {age}s old against a {ttl}s TTL (holder {:?}): no live leader",
                leader.pod_identity
            ),
        );
    } else {
        r.push(
            "I8",
            Verdict::Pass,
            format!("leader {:?} renewed {age}s ago", leader.pod_identity),
        );
    }
}

/// I10 ARTIFACT REACHABILITY (the artifact reachability check, design § 5 change 3 + § 3's artifact rule).
///
/// > A WAL control event may reference an immutable artifact by content hash,
/// > and that artifact must remain retained for every PITR point that
/// > references it.
///
/// Without it, retention can keep `SetCodebook(v8)` and collect the v8 codebook:
/// the event is present and unreplayable, which is a WAL hole by another route.
/// § 3 notes this generalises MSF § 4b's proposed I9 from the live generation to
/// every retained PITR point.
///
/// TWO HALVES, REPORTED SEPARATELY, because they are different facts:
///
/// - EXISTENCE is checkable for every reference. A missing one is a Fail.
/// - INTEGRITY is checkable only where a hash was recorded. Every reference the
///   tree carries today is BY NAME (the payload chain names keys and hashes
///   nothing), so this half is `CouldNotMeasure` on a v1 snapshot. It becomes
///   real the moment pitr-16 emits hash-stamped references, and the parser
///   already accepts them so that card adds a producer rather than a reader.
fn check_i10(l: &Loaded, r: &mut Report) {
    // THE TWO WAYS THIS CHECK CAN BE BLIND, BEFORE ANY VERDICT ABOUT
    // THE ARTIFACTS. Both mean the root set is INCOMPLETE, and an incomplete
    // root set makes every answer below it unsafe in the same direction: fewer
    // references reached, so fewer findings, so a cleaner-looking tree.
    //
    // Reported as Fail rather than CouldNotMeasure because the graph is
    // demonstrably broken here, not merely unreadable: a malformed reference
    // names no key that can ever exist, and an undecodable segment is
    // corruption in the object the reference would have come from.
    if !l.undecodable_wal_segments.is_empty() {
        r.push(
            "I10",
            Verdict::Fail,
            format!(
                "{} shipped WAL segment(s) could not be decoded, so any artifact a                  control op inside them names is MISSING FROM THIS CHECK's root set                  and would read as unreferenced to a sweep: {}",
                l.undecodable_wal_segments.len(),
                l.undecodable_wal_segments
                    .iter()
                    .map(|(n, why)| format!("{n} ({why})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        return;
    }
    if !l.malformed_artifact_refs.is_empty() {
        r.push(
            "I10",
            Verdict::Fail,
            format!(
                "{} control-op artifact reference(s) name no placeable key. MSF-SPEC 3.8                  makes a reference 64 lowercase hex characters and says a malformed one                  is unplaceable rather than normalisable, because lowercasing mints a                  SECOND key for the same bytes and then a sweep deletes the copy nobody                  is holding: {}",
                l.malformed_artifact_refs.len(),
                l.malformed_artifact_refs
                    .iter()
                    .map(|(seq, r)| format!("seq {seq} -> {r:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        return;
    }
    if l.meta.is_none() {
        r.push(
            "I10",
            Verdict::CouldNotMeasure,
            format!(
                "no meta.json under {} to read references from",
                l.root.label()
            ),
        );
        return;
    }
    if l.referenced.is_empty() {
        r.push(
            "I10",
            Verdict::CouldNotMeasure,
            format!(
                "this snapshot references no artifacts by key: no payload chain (a \
                 base-only snapshot), no hash-stamped references in meta, and no control \
                 op naming one in {} bytes of shipped WAL. Nothing to reach, which is \
                 not the same as everything reachable",
                l.wal_bytes_scanned
            ),
        );
        return;
    }

    let missing: Vec<&ReferencedArtifact> = l.referenced.iter().filter(|a| !a.present).collect();
    let mismatched: Vec<&ReferencedArtifact> = l
        .referenced
        .iter()
        .filter(|a| a.hash_ok == Some(false))
        .collect();

    if !missing.is_empty() || !mismatched.is_empty() {
        let mut detail = Vec::new();
        if !missing.is_empty() {
            detail.push(format!(
                "{} referenced artifact(s) DO NOT EXIST: {}",
                missing.len(),
                missing
                    .iter()
                    .map(|a| format!("{} (from {})", a.key, a.source))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !mismatched.is_empty() {
            detail.push(format!(
                "{} referenced artifact(s) HASH-MISMATCH: {}",
                mismatched.len(),
                mismatched
                    .iter()
                    .map(|a| format!("{} (from {})", a.key, a.source))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        r.push("I10", Verdict::Fail, detail.join("; "));
        return;
    }

    let hashed = l.referenced.iter().filter(|a| a.hash_ok.is_some()).count();
    let unhashed = l.referenced.len() - hashed;
    if unhashed > 0 {
        r.push(
            "I10",
            Verdict::CouldNotMeasure,
            format!(
                "{} referenced artifact(s) all EXIST, and {unhashed} of them record no content \
                 hash, so their integrity is unverified rather than confirmed ({hashed} \
                 hash-verified)",
                l.referenced.len()
            ),
        );
    } else {
        r.push(
            "I10",
            Verdict::Pass,
            format!("{hashed} referenced artifact(s) exist and hash-match"),
        );
    }
}

/// I12 SERVING INTEGRITY (the serving chain change, MSF-SPEC § 3.9).
///
/// The serving chain's head names the physical prefix this shard serves. Two
/// things must hold: the prefix holds something, and the lineage it names has a
/// record (§ 3.7). A head pointing at a missing or empty prefix is the worst
/// finding in this document, because the namespace serves NOTHING and every
/// other check here can still pass while it is true: they read the dataset the
/// validator was pointed at, not the one the chain says is live.
///
/// AN ABSENT CHAIN IS A PASS, NOT A SILENCE. Name-identity resolution is the
/// normal state of a dataset nobody has promoted, and it is exactly what this
/// check must not report. Saying so out loud is deliberate: a check that emits
/// nothing on the common case trains a reader to skip its section, and this one
/// has a Fail arm they need to see.
///
/// WHAT THIS DOES NOT VERIFY, so the Pass is not read as more than it is: the
/// prefix is checked for CONTENT, not for a valid generation. Resolving a
/// generation means reading a COMMIT that is not primary yet, and a
/// validator that guessed at the layout under someone else's prefix would be
/// inventing a convention 3.9 explicitly leaves opaque.
fn check_i12(l: &Loaded, r: &mut Report) {
    // FAILURES FIRST, PASS ONLY WHEN THERE ARE NONE, the shape I11 uses. Two
    // findings under one invariant would otherwise let a reader (and every test
    // helper that takes the FIRST finding for an invariant) see a Pass while a
    // Fail sits behind it.
    let mut failed = false;

    for (name, why) in &l.unparsable_serving_entries {
        failed = true;
        r.push(
            "I12",
            Verdict::Fail,
            format!("serving-chain entry {name} is present and unreadable: {why}"),
        );
    }

    let Some((head_name, head)) = &l.serving_head else {
        if l.serving_objects > 0 {
            // Objects under the prefix and no readable head. The per-entry
            // findings above say WHY; this one says what it costs, which is
            // that resolution cannot be established in either direction.
            r.push(
                "I12",
                Verdict::CouldNotMeasure,
                format!(
                    "{} object(s) under the serving prefix and none readable as a head: \
                     which prefix serves this shard cannot be established, and an \
                     unreadable chain is not an absent one",
                    l.serving_objects
                ),
            );
            return;
        }
        r.push(
            "I12",
            Verdict::Pass,
            "no serving chain: this shard resolves by NAME, which is correct and is \
             the state of any dataset that has never been promoted"
                .to_string(),
        );
        return;
    };

    match l.served_prefix_populated {
        Some(false) => {
            failed = true;
            r.push(
                "I12",
                Verdict::Fail,
                format!(
                    "the serving head {head_name} names prefix {:?}, which holds NO \
                     objects: this namespace serves nothing, and every other check in \
                     this report read a different prefix",
                    head.prefix
                ),
            );
        }
        Some(true) => {}
        // Unreachable while a head exists; carried rather than unwrapped so a
        // later loader change cannot turn this into a panic inside a validator.
        None => r.push(
            "I12",
            Verdict::CouldNotMeasure,
            format!("serving head {head_name} was read but its prefix was not checked"),
        ),
    }

    // The lineage half, kept separate from the prefix half: a populated prefix
    // whose lineage has no record looks restorable and is unexplainable, and
    // one finding covering both would let either hide the other.
    if head.history_id.is_empty() {
        failed = true;
        r.push(
            "I12",
            Verdict::Fail,
            format!(
                "serving head {head_name} names no history_id, so what is served \
                 cannot be tied back to a lineage record"
            ),
        );
    } else if !l.lineage_records.contains_key(&head.history_id) {
        failed = true;
        r.push(
            "I12",
            Verdict::Fail,
            format!(
                "serving head {head_name} serves lineage {} and no lineage record \
                 exists for it: what is being served cannot be explained, and a \
                 consumer holding a position in it cannot learn what it forked from",
                head.history_id
            ),
        );
    }

    if !failed {
        r.push(
            "I12",
            Verdict::Pass,
            format!(
                "serving head {head_name} names a populated prefix {:?}, lineage {} \
                 recorded (promoted {}, {} chain entr{})",
                head.prefix,
                head.history_id,
                if head.promoted_at.is_empty() {
                    "at an unrecorded time"
                } else {
                    head.promoted_at.as_str()
                },
                l.serving_objects,
                if l.serving_objects == 1 { "y" } else { "ies" }
            ),
        );
    }
}

/// I11 LINEAGE CLOSURE (the lineage records change, MSF-SPEC § 3.7).
///
/// Every `history_id` this dataset OBSERVES has a lineage record, and the
/// parent relation closes: following `parent_history_id` from any record
/// reaches a record with a null parent.
///
/// WHY BOTH HALVES. A missing record and a dangling parent are different
/// failures with the same symptom at a consumer. A held position in an expired
/// history is resolved by walking records, so a gap anywhere on the path makes
/// that position unresolvable, and nothing at the consumer can say whether the
/// record was never written or was written and lost.
///
/// WHAT IS NOT A FINDING, stated because both look like absence:
///
///   - `owner.json` present with NO `history_id`. That is a leg still
///     recovering, and the absence is load-bearing: it is what makes `WalTail`
///     refuse to serve a tail. Reporting it would train a reader to ignore I11.
///   - No records AND no observable history_id. A dataset that has never
///     completed a replay has nothing to have recorded.
///
/// A dataset whose lineages predate the record format reports Fail here, and
/// that is correct rather than noise: the chain genuinely cannot be walked. The
/// backfill shape is a spec question because reconstructing `minted_at` would
/// mean inventing it.
fn check_i11(l: &Loaded, r: &mut Report) {
    for (name, why) in &l.unparsable_lineage_records {
        r.push(
            "I11",
            Verdict::Fail,
            format!("lineage record {name} is present and unreadable: {why}"),
        );
    }

    // Every id the dataset observes: the live one, plus every parent any
    // record names. A record's own id is observable by construction.
    let mut observed: BTreeSet<String> = BTreeSet::new();
    if let Some(owner) = &l.owner_lineage {
        if let Some(h) = &owner.history_id {
            observed.insert(h.clone());
        }
        if let Some(p) = &owner.parent_history_id {
            observed.insert(p.clone());
        }
    }
    for rec in l.lineage_records.values() {
        if let Some(p) = &rec.parent_history_id {
            observed.insert(p.clone());
        }
    }

    if observed.is_empty() {
        r.push(
            "I11",
            Verdict::CouldNotMeasure,
            format!(
                "no history_id is observable (owner.json {}, {} record(s)): a leg                  that has never completed a replay has no lineage to close",
                if l.owner_lineage.is_some() {
                    "present"
                } else {
                    "absent"
                },
                l.lineage_records.len()
            ),
        );
        return;
    }

    let missing: Vec<&String> = observed
        .iter()
        .filter(|h| !l.lineage_records.contains_key(*h))
        .collect();
    if !missing.is_empty() {
        r.push(
            "I11",
            Verdict::Fail,
            format!(
                "{} of {} observable history_id(s) have no lineage record: {}. A                  consumer holding a position in one of these cannot learn what it                  forked from",
                missing.len(),
                observed.len(),
                missing
                    .iter()
                    .map(|h| h.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }

    // Closure, walked per record so a dangling parent names its own chain.
    let mut dangling: Vec<String> = Vec::new();
    for start in l.lineage_records.keys() {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut cur = start.as_str();
        loop {
            if !seen.insert(cur) {
                dangling.push(format!("{start} -> ... -> {cur} (cycle)"));
                break;
            }
            let Some(rec) = l.lineage_records.get(cur) else {
                dangling.push(format!("{start} -> ... -> {cur} (no record)"));
                break;
            };
            match &rec.parent_history_id {
                None => break,
                Some(p) => cur = p.as_str(),
            }
        }
    }
    if !dangling.is_empty() {
        r.push(
            "I11",
            Verdict::Fail,
            format!(
                "{} lineage chain(s) do not close at a null parent: {}",
                dangling.len(),
                dangling.join("; ")
            ),
        );
    }

    if missing.is_empty() && dangling.is_empty() && l.unparsable_lineage_records.is_empty() {
        r.push(
            "I11",
            Verdict::Pass,
            format!(
                "{} observable history_id(s), all recorded, every chain closes at a                  null parent ({} record(s))",
                observed.len(),
                l.lineage_records.len()
            ),
        );
    }
}
