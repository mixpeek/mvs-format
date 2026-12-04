//! A synthetic `.mvs` prefix builder, and one seeded violation per invariant.
//!
//! ⚠ WHAT THESE TESTS CAN AND CANNOT PROVE. The builder below emits bytes from
//! MSF-SPEC, and the parser under test reads bytes from MSF-SPEC. If both share
//! a misreading of the spec, every test here passes and the reader is still
//! wrong — which is not hypothetical, because the § 3.4 byte table was wrong
//! until 2026-09-02 and anything written from it read garbage.
//!
//! So these fixtures prove the INVARIANT LOGIC: that fsck reports a seeded
//! violation and stays quiet on a clean tree. What proves the BYTE LAYOUT is the
//! round-trip test in shard-rs, which feeds this parser a blob from the real
//! serializer. Neither test replaces the other.

use msf_read::{fsck, prefix::Dataset};
use std::io::Write;
use std::path::Path;

const NS: &str = "default";
const SHARD: &str = "s0";
const NOW: u64 = 1_756_000_000;

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut f = std::fs::File::create(&p).unwrap();
    f.write_all(bytes).unwrap();
}

/// A v3 partition blob, per the corrected § 3.4 table.
fn partition_blob(
    partition_id: u32,
    dim: u32,
    ids: &[&str],
    deleted: &[u32],
    vectors: bool,
) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"LIRE_P\0\x03");
    b.extend_from_slice(&partition_id.to_le_bytes());
    b.extend_from_slice(&dim.to_le_bytes());
    for i in 0..dim {
        b.extend_from_slice(&(i as f32).to_le_bytes());
    }
    b.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    for id in ids {
        b.extend_from_slice(&(id.len() as u16).to_le_bytes());
        b.extend_from_slice(id.as_bytes());
    }
    b.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
    for d in deleted {
        b.extend_from_slice(&d.to_le_bytes());
    }
    b.push(if vectors { 1 } else { 0 });
    if vectors {
        // f16, two bytes per component; the parser only measures the span.
        b.extend(std::iter::repeat(0u8).take(ids.len() * dim as usize * 2));
    }
    b.push(0); // has_pq
    b
}

fn manifest_bytes(files: Option<Vec<String>>, partition_count: Option<u64>, dim: u32) -> Vec<u8> {
    let mut header = serde_json::json!({ "dim": dim, "metric": "cosine", "total_points": 2 });
    if let Some(f) = files {
        header["partition_files"] = serde_json::json!(f);
    }
    if let Some(pc) = partition_count {
        header["partition_count"] = serde_json::json!(pc);
    }
    let json = serde_json::to_vec(&header).unwrap();
    let mut b = Vec::new();
    b.extend_from_slice(b"LIRE_MN\0");
    b.extend_from_slice(&[0u8; 7]);
    b.push(0x01);
    b.extend_from_slice(&(json.len() as u32).to_le_bytes());
    b.extend_from_slice(&json);
    b
}

fn seal(body: &[u8]) -> Vec<u8> {
    msf_read::format::digest::seal(body)
}

fn shard_bin_with_valid_trailer(body: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut img = Vec::from(*b"MVS_SNAP");
    img.extend_from_slice(body);
    let mut h = Sha256::new();
    h.update(&img);
    let digest = h.finalize();
    img.extend_from_slice(b"MVS_CSUM");
    img.push(1);
    img.extend_from_slice(&digest);
    img
}

/// A tree that satisfies every invariant this reader can conclude on.
fn healthy(root: &Path) {
    let snap = format!("snapshots/{NS}/{SHARD}/latest");
    write(
        root,
        &format!("{snap}/meta.json"),
        serde_json::to_vec(&serde_json::json!({
            "namespace_id": NS, "shard_id": SHARD, "point_count": 2,
            "snapshot_size": 100, "format": "lire_rs_v1",
            "last_compacted_seq": 100,
        }))
        .unwrap()
        .as_slice(),
    );
    // MSF-SPEC 3.10: a healthy tree written by a current writer seals its
    // component members with a digest footer. `unfooted` below strips them to
    // model a tree written before the footer existed.
    write(
        root,
        &format!("{snap}/indexes/embedding/manifest.bin"),
        &seal(&manifest_bytes(Some(vec!["000000.bin".into()]), Some(1), 4)),
    );
    write(
        root,
        &format!("{snap}/indexes/embedding/partitions/000000.bin"),
        &seal(&partition_blob(0, 4, &["p1", "p2"], &[], true)),
    );
    write(root, &format!("{snap}/payloads.bin"), &seal(b"\x80"));
    write(
        root,
        &format!("{snap}/shard.bin"),
        &shard_bin_with_valid_trailer(b"body"),
    );
    write(root, &format!("wal/{NS}/{SHARD}/0000000090.wal"), b"seg");
    // the abutment sidecar change / MSF-SPEC 3.5.1 — a healthy tree is POST-BACKFILL: every segment
    // has its `.abut` sidecar and `abutment.ready` is stamped, so I5's interior
    // is checkable and passes. The sidecar reaches the highwater (200), because
    // the highwater is written from a sealed segment's own to_seq and a newest
    // segment ending below it is a real hole.
    write(
        root,
        &format!("wal/{NS}/{SHARD}/0000000090.0000000200.abut"),
        b"",
    );
    write(root, &format!("wal/{NS}/{SHARD}/abutment.ready"), b"");
    // Highwater ABOVE the replay floor on purpose: that is the state with a span
    // to cover, and therefore the one where I5's interior limit is real. With
    // them equal there is nothing to replay and I5 legitimately passes, which
    // would make the control assert the wrong thing.
    write(
        root,
        &format!("wal/{NS}/{SHARD}/highwater.json"),
        serde_json::to_vec(&serde_json::json!({ "highwater": 200 }))
            .unwrap()
            .as_slice(),
    );
    write(
        root,
        &format!("leader/{NS}/{SHARD}/leader.json"),
        serde_json::to_vec(&serde_json::json!({
            "pod_identity": "mvs-primary-0", "promoted_at_epoch": NOW - 10
        }))
        .unwrap()
        .as_slice(),
    );
    // a healthy tree under MSF-SPEC 3.7 publishes a history_id and has
    // a record for it. Added here rather than exempting I11 from the
    // unmeasured-invariants meta-test, because a tree with no lineage record is
    // no longer a healthy tree, and exempting it would let the exemption list
    // absorb a real gap.
    write(
        root,
        &format!("wal/{NS}/{SHARD}/owner.json"),
        serde_json::to_vec(&serde_json::json!({
            "boot_id": "boot-healthy",
            "generation": 1,
            "history_id": "hist-healthy",
        }))
        .unwrap()
        .as_slice(),
    );
    write(
        root,
        &format!("lineages/{NS}/{SHARD}/hist-healthy.json"),
        serde_json::to_vec(&serde_json::json!({
            "parent_history_id": serde_json::Value::Null,
            "fork_seq": 0,
            "minted_at": "2026-09-03T00:00:00+00:00",
            "boot_id": "boot-healthy",
        }))
        .unwrap()
        .as_slice(),
    );
}

/// Move `healthy()`'s METADATA under `gen/<gen_id>/` and publish a commit
/// naming it, which is the post-the gen/ metadata move-cutover shape and the shape a PITR fork
/// has. Blobs and `shard.bin` stay where they are, because a generation shares
/// them.
///
/// A COPY rather than a rename for meta.json would let a validator reading the
/// wrong root pass by accident, so this MOVES: after it, `latest/` has no
/// meta.json and no manifest, and anything still reading there reports absence.
fn generation_rooted(root: &Path, gen_id: &str, chain_seq: u64) {
    let latest = format!("snapshots/{NS}/{SHARD}/latest");
    let gen = format!("snapshots/{NS}/{SHARD}/gen/{gen_id}");
    for rel in [
        "meta.json".to_string(),
        "indexes/embedding/manifest.bin".to_string(),
    ] {
        let from = root.join(format!("{latest}/{rel}"));
        if from.exists() {
            let to = root.join(format!("{gen}/{rel}"));
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::rename(&from, &to).unwrap();
        }
    }
    write(
        root,
        &format!(
            "snapshots/{NS}/{SHARD}/commits/{:020}-{:020}.json",
            1u64, chain_seq
        ),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generation": gen_id,
            "version": chain_seq,
        }))
        .unwrap()
        .as_slice(),
    );
}

async fn check(root: &Path) -> fsck::Report {
    let ds = Dataset::local(root.to_str().unwrap(), NS, SHARD).unwrap();
    fsck::run(&ds, NOW, 300).await.unwrap()
}

fn verdict(r: &fsck::Report, inv: &str) -> fsck::Verdict {
    r.findings
        .iter()
        .find(|f| f.invariant == inv)
        .unwrap()
        .verdict
}

fn detail(r: &fsck::Report, inv: &str) -> String {
    r.findings
        .iter()
        .find(|f| f.invariant == inv)
        .unwrap()
        .detail
        .clone()
}

/// THE CONTROL. Without it, every fixture below could be failing for a reason
/// unrelated to the violation it seeds.
#[tokio::test]
async fn a_healthy_tree_reports_no_failures() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let r = check(d.path()).await;
    assert_eq!(
        r.failed(),
        0,
        "healthy tree must not fail: {:#?}",
        r.findings
    );
    for inv in ["I1", "I2", "I3", "I4", "I6", "I7", "I8", "I15"] {
        assert_eq!(
            verdict(&r, inv),
            fsck::Verdict::Pass,
            "{inv}: {}",
            detail(&r, inv)
        );
    }
    // I5 now checks the INTERIOR, not just the endpoints: the replay floor sits
    // below the highwater so there is a span to cover, every segment carries an
    // `.abut` sidecar and `abutment.ready` is stamped, so the abutment is
    // verifiable from names alone (the abutment sidecar change, MSF-SPEC 3.5.1).
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("ABUT with no interior gap"),
        "the pass must say what it checked, since I5 spent a long time saying \
         it could not: {}",
        detail(&r, "I5")
    );
}

/// The other I5 branch, so "unmeasurable" is not the only thing I5 ever says.
/// With the replay floor at or above the highwater there is no span to cover,
/// and that IS conclusive.
#[tokio::test]
async fn i5_passes_when_there_is_nothing_to_replay() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("wal/{NS}/{SHARD}/highwater.json"),
        serde_json::to_vec(&serde_json::json!({ "highwater": 100 }))
            .unwrap()
            .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I5")
    );
    assert!(detail(&r, "I5").contains("nothing to replay"));
}

/// § 3.4 reader rule: refuse unknown section layouts rather than skip them.
///
/// A blob with bytes past the last section this build knows is a layout from a
/// writer this build does not understand. Skipping the remainder would parse the
/// prefix successfully and report a partition whose real contents are unread,
/// which is the quiet half of the failure the corrected byte table caused: the
/// old table's readers did not error, they read garbage.
///
/// Found by mutation: deleting this check left every test green.
#[tokio::test]
async fn a_blob_with_bytes_past_the_last_known_section_is_refused() {
    let good = partition_blob(0, 4, &["p1"], &[], true);
    msf_read::format::partition::parse(&good).expect("the fixture itself must be valid");

    let mut trailing = good.clone();
    trailing.extend_from_slice(b"an unknown section this build cannot read");
    let err = msf_read::format::partition::parse(&trailing)
        .expect_err("trailing bytes must be refused, not skipped");
    assert!(
        err.to_string().contains("trailing bytes"),
        "the refusal must name what it refused: {err}"
    );

    // And the same rule one level up: fsck must not score such a blob as paired.
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/partitions/000000.bin"),
        &trailing,
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I1"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I1")
    );
}

/// An unknown magic is a version this build does not implement. Refusing is the
/// same rule; parsing it as v3 would read a v5 body through a v3 layout.
#[tokio::test]
async fn a_blob_with_an_unknown_magic_is_refused() {
    let mut future = partition_blob(0, 4, &["p1"], &[], true);
    future[7] = 0x09; // LIRE_P\0\x09
    let err = msf_read::format::partition::parse(&future)
        .expect_err("an unknown blob version must be refused");
    assert!(
        err.to_string().contains("unknown partition blob magic"),
        "got: {err}"
    );
}

/// I1: ids with no physical row. Countable and unsearchable, the orphan-id class/the pairing skip.
#[tokio::test]
async fn i1_catches_ids_with_no_rows() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/partitions/000000.bin"),
        &partition_blob(0, 4, &["p1", "p2"], &[], false),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I1"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I1")
    );
    assert!(detail(&r, "I1").contains("no vectors"));
}

/// I2: fewer live rows than the declared point count means points with no row.
#[tokio::test]
async fn i2_catches_points_with_no_row() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/meta.json"),
        serde_json::to_vec(&serde_json::json!({
            "namespace_id": NS, "shard_id": SHARD, "point_count": 9,
            "format": "lire_rs_v1", "last_compacted_seq": 100,
        }))
        .unwrap()
        .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I2"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I2")
    );
    assert!(detail(&r, "I2").contains("7 point(s) have no row"));
}

/// I3 phantom: the manifest names a blob that does not exist.
#[tokio::test]
async fn i3_catches_a_manifest_naming_a_missing_blob() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/manifest.bin"),
        &manifest_bytes(
            Some(vec!["000000.bin".into(), "000009.bin".into()]),
            Some(2),
            4,
        ),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I3")
    );
    assert!(detail(&r, "I3").contains("do not exist"));
}

/// I3 orphan: a blob exists that the manifest does not name.
#[tokio::test]
async fn i3_catches_a_blob_the_manifest_does_not_name() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/partitions/000001.bin"),
        &partition_blob(1, 4, &["p3"], &[], true),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I3")
    );
    assert!(detail(&r, "I3").contains("does not name"));
}

/// § 3.3: a manifest with no `partition_files` is UNVERIFIABLE, never
/// "declares nothing". The distinction is the whole point of the by-name partition declaration.
#[tokio::test]
async fn i3_reports_a_manifest_without_partition_files_as_unverifiable() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/manifest.bin"),
        &manifest_bytes(None, Some(1), 4),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::CouldNotMeasure,
        "an absent declaration removes the check; it must not pass it: {}",
        detail(&r, "I3")
    );
}

/// I4: a frontier above the shipped highwater LOSES WRITES.
#[tokio::test]
async fn i4_catches_a_frontier_above_the_highwater() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("wal/{NS}/{SHARD}/highwater.json"),
        serde_json::to_vec(&serde_json::json!({ "highwater": 50 }))
            .unwrap()
            .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I4"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I4")
    );
    assert!(detail(&r, "I4").contains("exceeds shipped highwater"));
}

/// I5: the endpoint case names alone CAN decide, and the one that matters.
/// Every segment starting above the replay floor makes the span unreplayable
/// (the dead-lineage incident dead-lineage shape).
#[tokio::test]
async fn i5_catches_an_oldest_segment_above_the_replay_floor() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    std::fs::remove_file(d.path().join(format!("wal/{NS}/{SHARD}/0000000090.wal"))).unwrap();
    write(
        d.path(),
        &format!("wal/{NS}/{SHARD}/0000000200.wal"),
        b"seg",
    );
    write(
        d.path(),
        &format!("wal/{NS}/{SHARD}/highwater.json"),
        serde_json::to_vec(&serde_json::json!({ "highwater": 300 }))
            .unwrap()
            .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    assert!(detail(&r, "I5").contains("unreplayable"));
}

/// I6: a corrupted body against an unchanged trailer.
#[tokio::test]
async fn i6_catches_a_checksum_mismatch() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let mut img = shard_bin_with_valid_trailer(b"body");
    img[9] ^= 0xff; // flip a byte inside the body, leave the trailer intact
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/shard.bin"),
        &img,
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I6"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I6")
    );
}

/// And the third value: no trailer is UNVERIFIED, not verified.
#[tokio::test]
async fn i6_reports_a_missing_trailer_as_unmeasured_not_clean() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let mut img = Vec::from(*b"MVS_SNAP");
    img.extend_from_slice(&[0u8; 64]);
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/shard.bin"),
        &img,
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I6"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I6")
    );
}

/// I7: an unrecognised format identity refuses loudly (§ 1).
#[tokio::test]
async fn i7_refuses_an_unknown_format() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/meta.json"),
        serde_json::to_vec(&serde_json::json!({
            "namespace_id": NS, "shard_id": SHARD, "point_count": 2,
            "format": "lire_rs_v9_from_the_future", "last_compacted_seq": 100,
        }))
        .unwrap()
        .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I7"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I7")
    );
    assert!(detail(&r, "I7").contains("does not implement"));
}

/// I8: a lease older than its TTL means no live leader.
#[tokio::test]
async fn i8_catches_a_stale_leader_lease() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("leader/{NS}/{SHARD}/leader.json"),
        serde_json::to_vec(&serde_json::json!({
            "pod_identity": "mvs-primary-0", "promoted_at_epoch": NOW - 4000
        }))
        .unwrap()
        .as_slice(),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I8"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I8")
    );
    assert!(detail(&r, "I8").contains("no live leader"));
}

/// An unparsable blob must never be scored as a pairing pass. Its pairing is
/// UNKNOWN, and reporting unknown as clean is the failure this whole crate's
/// three-valued discipline exists to prevent.
#[tokio::test]
async fn an_unparsable_blob_is_unmeasured_not_paired() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/embedding/partitions/000000.bin"),
        b"LIRE_P\0\x09garbage",
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I1"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I1")
    );
    assert!(detail(&r, "I1").contains("could not be parsed"));
}

// ── I10: artifact reachability ──────────────────────────────────

/// Write a meta.json carrying a payload chain and, optionally, hash-stamped
/// references. `write_meta_refs` is separate from `healthy` so the reachability
/// fixtures do not perturb the invariants above.
fn meta_with_refs(root: &Path, chain: &[&str], referenced: &[(&str, &str)]) {
    let mut m = serde_json::json!({
        "namespace_id": NS, "shard_id": SHARD, "point_count": 2,
        "format": "lire_rs_v1", "last_compacted_seq": 100,
    });
    if !chain.is_empty() {
        m["payload_chain"] = serde_json::json!(chain
            .iter()
            .map(|k| serde_json::json!({ "from": 1, "to": 2, "key": k }))
            .collect::<Vec<_>>());
    }
    if !referenced.is_empty() {
        m["referenced_artifacts"] = serde_json::json!(referenced
            .iter()
            .map(|(k, h)| serde_json::json!({ "key": k, "sha256": h }))
            .collect::<Vec<_>>());
    }
    write(
        root,
        &format!("snapshots/{NS}/{SHARD}/latest/meta.json"),
        serde_json::to_vec(&m).unwrap().as_slice(),
    );
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// A referenced payload-delta segment that does not exist is the PITR-equivalent
/// of a WAL hole: the reference is retained and the thing it points at is gone.
#[tokio::test]
async fn i10_catches_a_referenced_artifact_that_does_not_exist() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    meta_with_refs(
        d.path(),
        &["latest/payload_delta/0000000100-0000000250.bin"],
        &[],
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I10")
    );
    assert!(detail(&r, "I10").contains("DO NOT EXIST"));
    assert!(detail(&r, "I10").contains("meta.payload_chain"));
}

/// Present, so existence passes; and with no hash recorded the integrity half is
/// UNMEASURED rather than clean. Reporting "exists" as "verified" is the
/// conflation the whole crate refuses.
#[tokio::test]
async fn i10_reports_a_reference_with_no_recorded_hash_as_unmeasured() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let key = "latest/payload_delta/0000000100-0000000250.bin";
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/{key}"),
        b"delta bytes",
    );
    meta_with_refs(d.path(), &[key], &[]);
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I10")
    );
    assert!(detail(&r, "I10").contains("record no content hash"));
}

/// THE SEEDED HASH MISMATCH the card asks for. A hash-stamped reference whose
/// bytes changed underneath it is a restored namespace serving with an artifact
/// the format cannot account for.
#[tokio::test]
async fn i10_catches_a_seeded_hash_mismatch() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let key = "latest/artifacts/codebook-v8.bin";
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/{key}"),
        b"the real codebook",
    );
    // Stamp the hash of DIFFERENT bytes.
    let wrong = sha256_hex(b"a codebook that is not this one");
    meta_with_refs(d.path(), &[], &[(key, &wrong)]);
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I10")
    );
    assert!(detail(&r, "I10").contains("HASH-MISMATCH"));
    assert!(detail(&r, "I10").contains("meta.referenced_artifacts"));
}

/// And the control: the SAME fixture with the right hash passes. Without this,
/// the mismatch test could be passing because I10 fails on every hash-stamped
/// reference.
#[tokio::test]
async fn i10_passes_when_the_recorded_hash_matches() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let key = "latest/artifacts/codebook-v8.bin";
    let body = b"the real codebook";
    write(d.path(), &format!("snapshots/{NS}/{SHARD}/{key}"), body);
    meta_with_refs(d.path(), &[], &[(key, &sha256_hex(body))]);
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I10")
    );
    assert!(detail(&r, "I10").contains("hash-match"));
}

/// A snapshot that references nothing is UNMEASURED, not clean. "Nothing to
/// reach" and "everything reachable" are different answers and I10 must not
/// return the second for the first.
#[tokio::test]
async fn i10_reports_a_snapshot_with_no_references_as_unmeasured() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I10")
    );
    assert!(detail(&r, "I10").contains("references no artifacts"));
}

/// AN EMPTY PREFIX IS NOT A CLEAN ONE.
///
/// Every check returns could_not_measure for want of an input, nothing fails,
/// and the report reads as a healthy tree with some unpinnable invariants. Wrong
/// bucket, wrong namespace and wrong shard all land here, and they are the three
/// easiest things to mistype. `found_a_dataset` is what the CLI refuses on.
#[tokio::test]
async fn an_empty_prefix_is_not_reported_as_a_clean_dataset() {
    let d = tempfile::tempdir().unwrap();
    let r = check(d.path()).await;
    assert_eq!(r.failed(), 0, "nothing can fail when nothing is present");
    assert!(
        !r.found_a_dataset(),
        "and that is exactly why the absence of failures must not read as health"
    );
    assert_eq!(r.objects_read, 0);

    // The control: a real tree reports objects, so the guard is about emptiness
    // rather than always firing.
    let d2 = tempfile::tempdir().unwrap();
    healthy(d2.path());
    let r2 = check(d2.path()).await;
    assert!(r2.found_a_dataset());
    assert!(r2.objects_read >= 5, "objects_read = {}", r2.objects_read);
}

/// The healthy tree has no failures, and exactly ONE unmeasured verdict remains:
/// I10's integrity half, which needs hash-stamped references the format does not
/// carry yet.
///
/// I5 LEFT THIS LIST on 2026-09-04. Its interior was unmeasurable because
/// a segment name carries `from_seq` and not `to_seq`; the `.abut` sidecar puts
/// the `to_seq` in a sibling's name, so abutment is now checkable from one
/// listing. Pinned as a LIST rather than a count so both directions are visible:
/// a third invariant quietly becoming unmeasurable, and this one quietly
/// regressing back.
#[tokio::test]
async fn the_healthy_tree_is_unmeasured_only_where_the_format_cannot_conclude() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let r = check(d.path()).await;
    assert_eq!(r.failed(), 0, "{:#?}", r.findings);
    let unmeasured: Vec<&str> = r
        .findings
        .iter()
        .filter(|f| f.verdict == fsck::Verdict::CouldNotMeasure)
        .map(|f| f.invariant)
        .collect();
    assert_eq!(
        unmeasured,
        vec!["I10"],
        "only I10 (integrity half, no hash-stamped references yet) may be \
         unmeasured on a healthy v1 tree. I5's interior became checkable with the \
         abutment sidecar; if it is back in this list, a healthy tree has \
         stopped carrying sidecars or abutment.ready"
    );
}

// ── I5 anchored at the PITR replay floor ─────────────────────────────

/// Write a generation directory whose name encodes `seq`.
fn write_generation(root: &Path, seq: u64) {
    write(
        root,
        &format!("snapshots/{NS}/{SHARD}/gen/g-{seq:020}-boot1/meta.json"),
        b"{}",
    );
}

/// THE CARD'S GATE. The WAL is contiguous from `last_compacted_seq` and NOT
/// from an older retained generation, which is the hole nothing notices today:
/// serving replays from the snapshot frontier and is unaffected, while the
/// generation PITR promises to restore has become unrollable-forward.
///
/// `healthy()` puts `last_compacted_seq` at 100 and the oldest shipped segment
/// at 90, so coverage from 100 is fine. A generation at 50 moves the floor
/// below 90 and the span 50..90 has no segment at all.
#[tokio::test]
async fn i5_fails_when_the_wal_does_not_reach_the_oldest_generation() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write_generation(dir.path(), 50);

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "a generation at 50 with the oldest segment at 90 leaves 50..90 uncovered: {}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("the oldest retained generation"),
        "and it must say WHICH anchor made it fail, or an operator cannot tell \
         this from an ordinary frontier gap: {}",
        detail(&r, "I5")
    );
}

/// TWO generations, so "oldest" is distinguishable from "newest".
///
/// Every other test here has exactly one generation, which makes a min and a
/// max identical. Found by mutation: swapping the fold to `max` passed the whole
/// suite, and a max anchor would silently check a SHORTER span than PITR needs.
#[tokio::test]
async fn i5_anchors_at_the_oldest_generation_not_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write_generation(dir.path(), 50);
    write_generation(dir.path(), 95);

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "the OLDEST (50) is below the first segment at 90, so the span is uncovered. \
         Anchoring at the newest (95) would sit above it and report no problem: {}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("replay floor 50"),
        "and the floor it names must be the oldest: {}",
        detail(&r, "I5")
    );
}

/// THE CONTROL, and it is the whole reason the test above means anything: the
/// identical tree WITHOUT the generation does not fail, because coverage from
/// `last_compacted_seq` is genuinely fine. Without this, the failure above is
/// equally consistent with `healthy()` being broken.
#[tokio::test]
async fn i5_does_not_fail_on_the_same_tree_without_a_generation() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());

    let r = check(dir.path()).await;
    assert_ne!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "no generation means the floor is last_compacted_seq, which IS covered: {}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("last_compacted_seq (no generations)"),
        "{}",
        detail(&r, "I5")
    );
}

/// A generation NEWER than the snapshot frontier must not RAISE the floor. The
/// anchor is a minimum, so a fresh generation cannot shrink the span I5 checks
/// and thereby hide a gap below it.
#[tokio::test]
async fn i5_never_raises_the_floor_above_last_compacted_seq() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write_generation(dir.path(), 5_000);

    let r = check(dir.path()).await;
    assert!(
        detail(&r, "I5").contains("older than every generation"),
        "the floor must stay at last_compacted_seq: {}",
        detail(&r, "I5")
    );
    assert_ne!(verdict(&r, "I5"), fsck::Verdict::Fail);
}

/// the sequenced commit chain's chain entries carry the seq too, and a plane can hold entries whose
/// generation prefixes were already collected. The floor must see them.
#[tokio::test]
async fn i5_anchors_on_a_commit_chain_entry_as_well() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    // A REALISTIC chain entry: it names a generation, because a real
    // GenerationCommit always does. The pre-the metadata-root resolution change fixture wrote `{}`, which no
    // writer produces, and the resolution added there refuses it.
    generation_rooted(dir.path(), "g-00000000000000000050-boot1", 50);

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "a chain entry at 50 pins the floor exactly as a generation directory does: {}",
        detail(&r, "I5")
    );
}

/// An unparsable name under the generation prefixes must make I5 UNMEASURABLE,
/// not fall back to `last_compacted_seq`. Falling back would check a shorter
/// span than the contract needs and could report a pass over a hole.
#[tokio::test]
async fn i5_is_unmeasurable_when_a_generation_name_cannot_be_parsed() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write(
        dir.path(),
        &format!("snapshots/{NS}/{SHARD}/gen/NOT-A-GENERATION/x"),
        b"?",
    );

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("PITR replay floor is unknown"),
        "{}",
        detail(&r, "I5")
    );
}

// ── I11 lineage closure (MSF-SPEC 3.7) ─────────────────────────

/// Drop the lineage state `healthy()` installs, so an I11 test controls the
/// whole picture. Without this, a test asserting "no records" would silently be
/// asserting against the healthy fixture's one, and its verdict would be about
/// a dataset it did not build.
fn clear_lineage(root: &Path) {
    let _ = std::fs::remove_file(root.join(format!("wal/{NS}/{SHARD}/owner.json")));
    let _ = std::fs::remove_dir_all(root.join(format!("lineages/{NS}/{SHARD}")));
}

fn lineage(root: &Path, history_id: &str, parent: Option<&str>, fork_seq: u64) {
    write(
        root,
        &format!("lineages/{NS}/{SHARD}/{history_id}.json"),
        serde_json::to_vec(&serde_json::json!({
            "parent_history_id": parent,
            "fork_seq": fork_seq,
            "minted_at": "2026-09-03T00:00:00+00:00",
            "boot_id": format!("boot-{history_id}"),
        }))
        .unwrap()
        .as_slice(),
    );
}

fn owner(root: &Path, history_id: Option<&str>, parent: Option<&str>) {
    write(
        root,
        &format!("wal/{NS}/{SHARD}/owner.json"),
        serde_json::to_vec(&serde_json::json!({
            "boot_id": "boot-c",
            "generation": 3,
            "history_id": history_id,
            "parent_history_id": parent,
        }))
        .unwrap()
        .as_slice(),
    );
}

/// The healthy shape: a two-fork chain whose records close at a null parent.
#[tokio::test]
async fn i11_passes_on_a_chain_that_closes() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-c"), Some("hist-b"));
    lineage(d.path(), "hist-a", None, 0);
    lineage(d.path(), "hist-b", Some("hist-a"), 200);
    lineage(d.path(), "hist-c", Some("hist-b"), 100);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I11")
    );
    // The count is asserted so a check that saw ONE id and called it clean
    // cannot pass: the grandparent is only observable through a record.
    assert!(
        detail(&r, "I11").contains("3 record(s)"),
        "the pass must say how many records it walked: {}",
        detail(&r, "I11")
    );
}

/// The acceptance case: a record is gone and the chain no longer reaches A.
#[tokio::test]
async fn i11_reds_on_a_missing_record() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-c"), Some("hist-b"));
    lineage(d.path(), "hist-b", Some("hist-a"), 200);
    lineage(d.path(), "hist-c", Some("hist-b"), 100);
    // hist-a is observable (hist-b names it) and has no record.

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I11")
    );
    assert!(
        detail(&r, "I11").contains("hist-a"),
        "the finding must NAME the unresolvable lineage: {}",
        detail(&r, "I11")
    );
}

/// A parent named by a record that does not exist: the chain dangles rather
/// than closing, which is a different finding from the live id being absent.
#[tokio::test]
async fn i11_reds_on_a_dangling_parent() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-c"), None);
    lineage(d.path(), "hist-c", Some("hist-ghost"), 100);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I11")
    );
    assert!(
        detail(&r, "I11").contains("hist-ghost"),
        "the finding must name where the chain stopped: {}",
        detail(&r, "I11")
    );
}

/// A leg still RECOVERING is not a finding. `history_id` absent is what makes
/// WalTail refuse to serve a tail, and reporting it would train a reader to
/// ignore I11 on exactly the datasets it matters for.
#[tokio::test]
async fn i11_does_not_report_a_recovering_leg_as_a_gap() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), None, Some("hist-a"));
    lineage(d.path(), "hist-a", None, 0);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Pass,
        "an absent history_id means recovering, not missing: {}",
        detail(&r, "I11")
    );
}

/// Nothing observable at all is CouldNotMeasure, never Pass. A dataset that
/// never completed a replay has no lineage to close, and calling that clean is
/// how an absence answers a question it never measured.
#[tokio::test]
async fn i11_cannot_measure_a_dataset_that_never_minted() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I11")
    );
}

/// A present-but-unreadable record is corruption, and it must not read as a
/// gap: the two have different causes and different remedies.
#[tokio::test]
async fn i11_reds_on_an_unreadable_record_and_says_so() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-a"), None);
    lineage(d.path(), "hist-a", None, 0);
    write(
        d.path(),
        &format!("lineages/{NS}/{SHARD}/hist-junk.json"),
        b"{ this is not json",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I11")
    );
    assert!(
        detail(&r, "I11").contains("unreadable"),
        "the finding must say the record was PRESENT and unreadable, not \
         missing: {}",
        detail(&r, "I11")
    );
}

/// The case that separates the two I11 failures, found by mutation: disabling
/// either the missing-record check or the closure check left every test above
/// green, because each fixture happened to trip BOTH.
///
/// Here the live `history_id` has no record and NOTHING names it, so the
/// closure walk (which starts from records) sees a perfectly closed world and
/// only the missing-record check can fire.
#[tokio::test]
async fn i11_reds_when_only_the_live_id_is_unrecorded() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-live"), None);
    lineage(d.path(), "hist-other", None, 0);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I11")
    );
    let detail = detail(&r, "I11");
    assert!(
        detail.contains("hist-live") && detail.contains("no lineage record"),
        "only the missing-record check can fire here, and it must name the \
         live lineage: {detail}"
    );
    assert!(
        !detail.contains("do not close"),
        "the closure check must NOT fire: every record present closes at a \
         null parent, so a closure finding here would be spurious: {detail}"
    );
}

/// The mirror case: every observable id HAS a record, so the missing-record
/// check is silent, and only the closure walk can see that the chain never
/// reaches a null parent.
#[tokio::test]
async fn i11_reds_on_a_cycle_that_no_missing_record_would_reveal() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-x"), None);
    lineage(d.path(), "hist-x", Some("hist-y"), 10);
    lineage(d.path(), "hist-y", Some("hist-x"), 20);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I11"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I11")
    );
    let detail = detail(&r, "I11");
    assert!(
        detail.contains("cycle"),
        "the closure check must name the cycle: {detail}"
    );
    assert!(
        !detail.contains("no lineage record"),
        "every observable id here HAS a record, so a missing-record finding \
         would be wrong: {detail}"
    );
}

// ── the validator follows the COMMIT to the live generation ──────

/// THE CARD'S FINDING, as a test. Before this, a generation-rooted dataset
/// reported I2, I4, I5, I7 and I10 as "no meta.json" while the meta.json sat
/// under `gen/<id>/`, because the validator read `latest/` unconditionally.
///
/// The fixture MOVES the metadata rather than copying it, so a validator still
/// reading the old root cannot pass by accident.
#[tokio::test]
async fn a_generation_rooted_dataset_is_measured_at_the_generation() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    generation_rooted(d.path(), "g-00000000000000000100-boot1", 100);

    let r = check(d.path()).await;
    assert_eq!(
        r.validated_root, "gen/g-00000000000000000100-boot1 (chain head epoch 1, seq 100)",
        "the report must NAME what it validated, or an absent-artifact finding \
         cannot be told apart from the validator reading the wrong prefix"
    );
    for inv in ["I2", "I7"] {
        assert_ne!(
            verdict(&r, inv),
            fsck::Verdict::CouldNotMeasure,
            "{inv} must be measurable at the resolved generation; it read: {}",
            detail(&r, inv)
        );
    }
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Pass,
        "the manifest moved with the generation and the blobs did not, which is \
         the layout the gen/ metadata move produces: {}",
        detail(&r, "I3")
    );
}

/// Which indexes a dataset HAS is a property of the resolved generation, not of
/// the blob prefix.
///
/// Found by mutation: listing index names from the blob root instead of the
/// metadata root survived every test above, because the fixture leaves the
/// blob prefix's index directory in place and the two roots agree on the name.
/// They stop agreeing the moment a generation DROPS an index: its blobs are
/// still in `latest/indexes/<name>/partitions/` until the janitor collects
/// them, and reporting on that index would be a finding about something no
/// reader can see.
#[tokio::test]
async fn an_index_the_live_generation_dropped_is_not_reported() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    generation_rooted(d.path(), "g-00000000000000000100-boot1", 100);
    // Blobs for an index the generation does not carry: no manifest under
    // gen/, only partitions under the blob root.
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/latest/indexes/dropped/partitions/000000.bin"),
        &partition_blob(0, 4, &["z1"], &[], true),
    );

    let r = check(d.path()).await;
    for f in &r.findings {
        assert!(
            !f.detail.contains("dropped"),
            "{} reports on an index the resolved generation does not carry, \
             which is a finding about something no reader can see: {}",
            f.invariant,
            f.detail
        );
    }
    // CONTROL: the index it DOES carry is still reported, so the assertion
    // above is about scope rather than about fsck having stopped looking.
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I3")
    );
    assert!(
        detail(&r, "I3").contains("1 index manifest"),
        "exactly the generation's own index: {}",
        detail(&r, "I3")
    );
}

/// The pre-cutover layout must be UNCHANGED. Every dataset in production today
/// has no commit chain, and a regression here would be invisible in the tests
/// above because they all build a chain.
#[tokio::test]
async fn a_dataset_with_no_commit_chain_is_still_measured_at_latest() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());

    let r = check(d.path()).await;
    assert_eq!(r.validated_root, "latest/");
    assert_eq!(
        verdict(&r, "I2"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I2")
    );
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I3")
    );
}

/// The chain orders by (epoch, seq), so a deposed writer's HIGHER seq under a
/// stale epoch must lose. Ordering by seq alone would resolve the fenced
/// writer's generation and validate a dataset no reader sees.
#[tokio::test]
async fn the_chain_head_is_ordered_by_epoch_before_seq() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    generation_rooted(d.path(), "g-00000000000000000100-boot1", 100);
    // A stale-epoch entry with a HIGHER seq, which is what a deposed writer
    // publishes: the store accepts it because the name is free.
    write(
        d.path(),
        &format!(
            "snapshots/{NS}/{SHARD}/commits/{:020}-{:020}.json",
            0u64, 999u64
        ),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generation": "g-00000000000000000999-deposed",
            "version": 999,
        }))
        .unwrap()
        .as_slice(),
    );

    let r = check(d.path()).await;
    assert!(
        r.validated_root.contains("g-00000000000000000100-boot1"),
        "epoch 1 seq 100 must beat epoch 0 seq 999: {}",
        r.validated_root
    );
    assert!(
        !r.validated_root.contains("deposed"),
        "the deposed writer's entry must never resolve: {}",
        r.validated_root
    );
}

/// A chain that is PRESENT and unresolvable is a REFUSAL, not a fallback.
///
/// Falling back to `latest/` would validate a different dataset than the one a
/// reader sees and report Pass on it, which is worse than refusing: the report
/// would be about a tree nobody reads.
#[tokio::test]
async fn an_unresolvable_chain_refuses_rather_than_falling_back_to_latest() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}/commits/not-a-coordinate.json"),
        b"{}",
    );

    let ds = Dataset::local(d.path().to_str().unwrap(), NS, SHARD).unwrap();
    let err = fsck::run(&ds, NOW, 300)
        .await
        .expect_err("an unresolvable chain must refuse");
    let msg = err.to_string();
    assert!(
        msg.contains("none parses as a coordinate"),
        "the refusal must say WHY it could not resolve: {msg}"
    );
}

/// A chain head that parses but names no generation is the same class: the
/// dataset says which generation is live and the reader could not read it.
#[tokio::test]
async fn a_chain_head_naming_no_generation_refuses() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!(
            "snapshots/{NS}/{SHARD}/commits/{:020}-{:020}.json",
            1u64, 100u64
        ),
        b"{}",
    );

    let ds = Dataset::local(d.path().to_str().unwrap(), NS, SHARD).unwrap();
    let err = fsck::run(&ds, NOW, 300)
        .await
        .expect_err("a head naming no generation must refuse");
    assert!(
        err.to_string().contains("does not name a generation"),
        "{err}"
    );
}

// ── I12: serving integrity (MSF-SPEC 3.9) ────────────────────────

fn serving_entry_name(epoch: u64, seq: u64) -> String {
    format!("{epoch:020}-{seq:010}")
}

fn promote(root: &Path, epoch: u64, seq: u64, prefix: &str, history_id: &str) {
    write(
        root,
        &format!("serving/{NS}/{SHARD}/{}", serving_entry_name(epoch, seq)),
        serde_json::to_vec(&serde_json::json!({
            "prefix": prefix,
            "history_id": history_id,
            "promoted_at": "2026-09-04T00:00:00+00:00",
            "boot_id": "boot-promote",
        }))
        .unwrap()
        .as_slice(),
    );
}

/// The common case, and the one a check must not stay silent on: nobody has
/// promoted, so resolution is by NAME.
#[tokio::test]
async fn i12_passes_on_a_dataset_that_has_never_been_promoted() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I12")
    );
    assert!(
        detail(&r, "I12").contains("resolves by NAME"),
        "the pass must say WHY it passed, or a reader learns to skip I12: {}",
        detail(&r, "I12")
    );
}

#[tokio::test]
async fn i12_passes_when_the_head_names_a_populated_prefix_with_a_recorded_lineage() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-fork"), None);
    lineage(d.path(), "hist-fork", None, 0);
    // A forked prefix with something in it, per 3.9's placement convention.
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}@hist-fork/latest/meta.json"),
        b"{}",
    );
    promote(
        d.path(),
        3,
        0,
        &format!("snapshots/{NS}/{SHARD}@hist-fork"),
        "hist-fork",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I12")
    );
    assert!(
        detail(&r, "I12").contains("hist-fork"),
        "the pass must name what is served: {}",
        detail(&r, "I12")
    );
}

/// The worst finding in the document: every other check can pass while this is
/// true, because they read the prefix the validator was pointed at rather than
/// the one the chain says is live.
#[tokio::test]
async fn i12_reds_when_the_head_names_an_empty_prefix() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-gone"), None);
    lineage(d.path(), "hist-gone", None, 0);
    // Promoted to a prefix that holds nothing. No objects were ever written
    // there, which is what a fork whose copy died halfway leaves behind.
    promote(
        d.path(),
        3,
        0,
        &format!("snapshots/{NS}/{SHARD}@hist-gone"),
        "hist-gone",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I12")
    );
    assert!(
        detail(&r, "I12").contains("serves nothing"),
        "unexpected detail: {}",
        detail(&r, "I12")
    );
    // The CONTROL that says this fixture is otherwise healthy: I1 still passes,
    // so the Fail above is about the serving head and not about a broken tree.
    assert_eq!(
        verdict(&r, "I1"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I1")
    );
}

#[tokio::test]
async fn i12_reds_when_the_served_lineage_has_no_record() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-a"), None);
    lineage(d.path(), "hist-a", None, 0);
    write(
        d.path(),
        &format!("snapshots/{NS}/{SHARD}@hist-unrecorded/latest/meta.json"),
        b"{}",
    );
    // The prefix is populated; the lineage it names has no record.
    promote(
        d.path(),
        3,
        0,
        &format!("snapshots/{NS}/{SHARD}@hist-unrecorded"),
        "hist-unrecorded",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I12")
    );
    assert!(
        detail(&r, "I12").contains("no lineage record"),
        "the prefix half is fine here, so the finding must name the LINEAGE \
         half: {}",
        detail(&r, "I12")
    );
}

/// An unreadable chain is not an absent one, and only an absent one licenses
/// name-identity resolution. Reporting Pass here is the silent downgrade this
/// check exists to prevent.
#[tokio::test]
async fn i12_does_not_read_an_unreadable_chain_as_an_absent_one() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    write(
        d.path(),
        &format!("serving/{NS}/{SHARD}/not-a-coordinate"),
        b"{}",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Fail,
        "an unparseable entry is a finding, not an absent chain: {}",
        detail(&r, "I12")
    );
    let details: Vec<String> = r
        .findings
        .iter()
        .filter(|f| f.invariant == "I12")
        .map(|f| f.detail.clone())
        .collect();
    assert!(
        !details.iter().any(|d| d.contains("resolves by NAME")),
        "a chain that exists and cannot be read must NEVER report name-identity \
         resolution: {details:?}"
    );
}

/// The head is the highest (epoch, seq), not the last one written. Seeded out
/// of order, and across the 9-to-10 boundary where unpadded names stop sorting.
#[tokio::test]
async fn i12_resolves_the_head_by_coordinate_not_by_write_order() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_lineage(d.path());
    owner(d.path(), Some("hist-head"), None);
    for h in ["hist-old", "hist-mid", "hist-head"] {
        lineage(d.path(), h, None, 0);
        write(
            d.path(),
            &format!("snapshots/{NS}/{SHARD}@{h}/latest/meta.json"),
            b"{}",
        );
    }
    // Written newest-first, and the true head is epoch 4 seq 10 — which sorts
    // BELOW seq 9 under any unpadded scheme.
    promote(
        d.path(),
        4,
        10,
        &format!("snapshots/{NS}/{SHARD}@hist-head"),
        "hist-head",
    );
    promote(
        d.path(),
        4,
        9,
        &format!("snapshots/{NS}/{SHARD}@hist-mid"),
        "hist-mid",
    );
    promote(
        d.path(),
        3,
        999,
        &format!("snapshots/{NS}/{SHARD}@hist-old"),
        "hist-old",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I12"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I12")
    );
    let detail = detail(&r, "I12");
    assert!(
        detail.contains("hist-head"),
        "the head must be epoch 4 seq 10: {detail}"
    );
    assert!(
        !detail.contains("hist-mid") && !detail.contains("hist-old"),
        "a deposed entry must not be reported as the head: {detail}"
    );
    assert!(
        detail.contains("3 chain entries"),
        "the pass must say how many entries it resolved across: {detail}"
    );
}

// ── I5 interior: abutment from sidecar names (MSF-SPEC 3.5.1) ──────

/// A shipped segment plus its `.abut` sidecar, the post-backfill shape.
fn shipped(root: &Path, from: u64, to: u64) {
    write(root, &format!("wal/{NS}/{SHARD}/{from:010}.wal"), b"seg");
    write(
        root,
        &format!("wal/{NS}/{SHARD}/{from:010}.{to:010}.abut"),
        b"",
    );
}

/// Drop the healthy fixture's single segment and its sidecar, so a test can lay
/// down its own chain without the default one abutting into it.
fn clear_wal_segments(root: &Path) {
    let dir = root.join(format!("wal/{NS}/{SHARD}"));
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.ends_with(".wal") || n.ends_with(".abut") {
            std::fs::remove_file(e.path()).unwrap();
        }
    }
}

/// THE FINDING I5 COULD NOT MAKE BEFORE. Two segments whose covered ranges do
/// not meet: the endpoints both look right, the first segment starts at the
/// floor and the last reaches the highwater, and the hole sits between them.
#[tokio::test]
async fn i5_catches_an_interior_gap_between_abutting_segments() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_wal_segments(d.path());
    shipped(d.path(), 90, 120);
    // 121..129 are in NO shipped segment.
    shipped(d.path(), 130, 200);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    let detail = detail(&r, "I5");
    assert!(
        detail.contains("121") && detail.contains("129"),
        "the finding must name the seqs that are missing, or an operator cannot \
         act on it: {detail}"
    );
}

/// The mirror: overlapping claims. One of the two sidecars is wrong, and which
/// one is not knowable from names, so the finding says so rather than guessing.
#[tokio::test]
async fn i5_catches_an_overlap_between_segments() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_wal_segments(d.path());
    shipped(d.path(), 90, 150);
    shipped(d.path(), 130, 200);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    assert!(detail(&r, "I5").contains("OVERLAP"), "{}", detail(&r, "I5"));
}

/// Before `abutment.ready`, a missing sidecar is a MIGRATION IN PROGRESS. Paging
/// on it would fire on every shard the backfill has not reached.
#[tokio::test]
async fn i5_is_unmeasured_when_a_sidecar_is_missing_before_readiness() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    std::fs::remove_file(d.path().join(format!("wal/{NS}/{SHARD}/abutment.ready"))).unwrap();
    std::fs::remove_file(
        d.path()
            .join(format!("wal/{NS}/{SHARD}/0000000090.0000000200.abut")),
    )
    .unwrap();

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("migration in progress, not a hole"),
        "{}",
        detail(&r, "I5")
    );
}

/// After it, the SAME absence is a finding. Readiness is the assertion that
/// every segment has a sidecar, so this says the assertion is false.
#[tokio::test]
async fn i5_fails_when_a_sidecar_is_missing_after_readiness() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    std::fs::remove_file(
        d.path()
            .join(format!("wal/{NS}/{SHARD}/0000000090.0000000200.abut")),
    )
    .unwrap();

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("abutment.ready is stamped"),
        "the finding must name WHY the absence is a finding here and not on the \
         shard next door: {}",
        detail(&r, "I5")
    );
}

/// A sidecar whose segment is gone asserts abutment for history that does not
/// exist. A finding in EVERY state, because no backfill progress makes it benign
/// and the janitor pairing rule exists to prevent it.
#[tokio::test]
async fn i5_catches_an_inverse_orphan_sidecar() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    // A segment the janitor collected, whose sidecar it did not.
    write(
        d.path(),
        &format!("wal/{NS}/{SHARD}/0000000050.0000000089.abut"),
        b"",
    );

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("history that no longer exists"),
        "{}",
        detail(&r, "I5")
    );
}

/// The tail. The highwater is written from a sealed segment's own to_seq, so a
/// newest segment ending below it means the highwater records entries that no
/// shipped object holds, and a restore from object storage cannot reach them.
#[tokio::test]
async fn i5_catches_a_tail_that_does_not_reach_the_highwater() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_wal_segments(d.path());
    shipped(d.path(), 90, 150);
    // highwater is 200.

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("recorded as durable and are in no shipped segment"),
        "{}",
        detail(&r, "I5")
    );
}

/// Three segments that abut cleanly across the whole span. The positive control
/// for every failure above: without it they could all be failing for a reason
/// unrelated to the break each one seeds.
#[tokio::test]
async fn i5_passes_on_a_chain_that_abuts_end_to_end() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    clear_wal_segments(d.path());
    shipped(d.path(), 90, 120);
    shipped(d.path(), 121, 160);
    shipped(d.path(), 161, 200);

    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I5"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I5")
    );
    assert!(
        detail(&r, "I5").contains("3 shipped segment(s) ABUT"),
        "the pass must say how many it walked, so a check that saw ONE segment \
         and called it clean cannot pass: {}",
        detail(&r, "I5")
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// `mvs explain`: the restore plan and its refusals.
//
// These sit beside the fsck fixtures and REUSE `healthy()` deliberately. A
// second builder would drift from this one, and a fixture that has drifted from
// the thing it models passes while proving nothing about it.
//
// WHAT THESE PIN, and it is a different question from every fsck test above.
// fsck asks whether the DATASET is well formed. A plan asks whether a PARTICULAR
// RANGE can be replayed. A WAL hole below the plan's floor is irrelevant to this
// restore and a hole inside its span makes the restore impossible, and both look
// identical to a whole-tree check.
// ─────────────────────────────────────────────────────────────────────────────

use msf_read::format::guarantees::HistoryGuarantees;
use msf_read::plan;

fn write_guarantees(root: &Path, g: &serde_json::Value) {
    write(
        root,
        &format!("snapshots/{NS}/{SHARD}/history/guarantees.json"),
        serde_json::to_vec(g).unwrap().as_slice(),
    );
}

async fn explain(root: &Path, spec: plan::TargetSpec) -> plan::RestorePlan {
    let ds = Dataset::local(root.to_str().unwrap(), NS, SHARD).unwrap();
    plan::build(&ds, &spec).await.unwrap()
}

fn refusal_invariants(p: &plan::RestorePlan) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = p.refusals.iter().map(|r| r.invariant).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// CONTROL for every refusal test below. A healthy tree with a reachable target
/// plans SOUND, so a refusal elsewhere is attributable to what that test seeded
/// rather than to the fixture being broken.
#[tokio::test]
async fn mp103_a_healthy_tree_plans_a_sound_restore() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    let p = explain(dir.path(), plan::TargetSpec::AfterSeq(150)).await;
    assert!(
        p.is_sound(),
        "healthy tree must plan sound, got: {:?}",
        p.refusals
    );
    assert_eq!(p.target_seq, Some(150));
    assert_eq!(p.highwater, Some(200));
    assert_eq!(
        p.destination_lineage.as_deref(),
        Some("hist-healthy"),
        "the plan must name where the restore lands"
    );
}

/// THE GUARANTEE TIERS, golden. One case per §4.3 tier plus the absent case,
/// because the absent case is the one that must NOT read as exact.
#[tokio::test]
async fn mp103_explain_reports_the_guarantee_tier_at_the_target() {
    for (label, g, target, want_tiers) in [
        (
            "no guarantees object at all",
            None,
            150u64,
            Vec::<&str>::new(),
        ),
        (
            "target below every frontier",
            Some(serde_json::json!({
                "schema_version": 1,
                "exact_history_from_seq": 180,
                "exact_timestamp_history_from_seq": 190,
                "full_control_history_from_seq": 195
            })),
            150,
            vec![],
        ),
        (
            "data-plane only",
            Some(serde_json::json!({
                "schema_version": 1, "exact_history_from_seq": 100
            })),
            150,
            vec!["data-plane exact"],
        ),
        (
            "data-plane and timestamp",
            Some(serde_json::json!({
                "schema_version": 1,
                "exact_history_from_seq": 100,
                "exact_timestamp_history_from_seq": 120
            })),
            150,
            vec!["data-plane exact", "timestamp exact"],
        ),
        (
            "all three",
            Some(serde_json::json!({
                "schema_version": 1,
                "exact_history_from_seq": 100,
                "exact_timestamp_history_from_seq": 120,
                "full_control_history_from_seq": 140
            })),
            150,
            vec!["data-plane exact", "timestamp exact", "control-plane exact"],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        healthy(dir.path());
        if let Some(g) = &g {
            write_guarantees(dir.path(), g);
        }
        let p = explain(dir.path(), plan::TargetSpec::AfterSeq(target)).await;
        assert_eq!(p.tiers, want_tiers, "tiers for case {label:?}");
        assert!(
            p.is_sound(),
            "case {label:?} must still be a SOUND plan: a weaker guarantee is not \
             an unsound restore, it is a restore worth less. Refusing it would \
             stop an operator recovering old data at all. Got {:?}",
            p.refusals
        );
        // The rendered form must SAY the tier. A plan whose JSON is right and
        // whose human output omits it is the form an operator actually reads.
        let out = plan::render(&p);
        if want_tiers.is_empty() {
            assert!(
                out.contains("none (legacy on every axis)"),
                "an absent guarantee must be printed as legacy, never omitted:\n{out}"
            );
        } else {
            for t in &want_tiers {
                assert!(out.contains(t), "render must name tier {t}:\n{out}");
            }
        }
    }
}

/// A WAL HOLE INSIDE THE SPAN IS REFUSED, AND NAMES I5.
#[tokio::test]
async fn mp103_a_seeded_wal_hole_refuses_the_plan_naming_i5() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    // Two segments with a gap between them: 90..=120 and 160..=200. Seqs
    // 121..=159 are covered by nothing.
    std::fs::remove_file(
        dir.path()
            .join(format!("wal/{NS}/{SHARD}/0000000090.0000000200.abut")),
    )
    .unwrap();
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000090.0000000120.abut"),
        b"",
    );
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000160.wal"),
        b"seg",
    );
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000160.0000000200.abut"),
        b"",
    );

    // A target ABOVE the hole must refuse: the replay has to cross it.
    let p = explain(dir.path(), plan::TargetSpec::AfterSeq(180)).await;
    assert!(!p.is_sound(), "a plan spanning a WAL hole must refuse");
    assert!(
        refusal_invariants(&p).contains(&"I5"),
        "the refusal must NAME the invariant, got {:?}",
        p.refusals
    );
    let d = &p
        .refusals
        .iter()
        .find(|r| r.invariant == "I5")
        .unwrap()
        .detail;
    assert!(
        d.contains("121") && d.contains("159"),
        "the refusal must name the missing seqs so an operator can act: {d}"
    );

    // THE DISCRIMINATING HALF. The same tree, a target BELOW the hole, plans
    // SOUND. Without this the test would pass on an implementation that refuses
    // any tree with a hole anywhere, which is the fsck question, not this one.
    let below = explain(dir.path(), plan::TargetSpec::AfterSeq(110)).await;
    assert!(
        below.is_sound(),
        "a hole ABOVE the target does not touch this restore, so the plan must \
         stand. Refusing here would make PITR unusable on any shard that has \
         ever lost a segment. Got {:?}",
        below.refusals
    );
}

/// A MISSING ARTIFACT IS REFUSED, AND NAMES I10.
#[tokio::test]
async fn mp103_a_missing_artifact_refuses_the_plan_naming_i10() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    // CONTROL first, in the same test: the tree plans sound before the deletion,
    // so the refusal below is attributable to the deletion and not to the
    // fixture.
    let before = explain(dir.path(), plan::TargetSpec::AfterSeq(150)).await;
    assert!(before.is_sound(), "control: {:?}", before.refusals);

    // I10 IS ABOUT `meta.referenced_artifacts`, NOT about partition blobs. A
    // manifest naming a missing blob is I3; I10 covers the payload base blob and
    // its delta chain, which the meta lists explicitly with hashes. My first
    // version of this test deleted a partition blob and asserted I10, which
    // would have passed only if I10 were checking something it does not.
    let meta_path = dir
        .path()
        .join(format!("snapshots/{NS}/{SHARD}/latest/meta.json"));
    let mut m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    m["referenced_artifacts"] = serde_json::json!([
        {"key": format!("snapshots/{NS}/{SHARD}/latest/payloads/base.bin"),
         "sha256": "0000000000000000000000000000000000000000000000000000000000000000"}
    ]);
    std::fs::write(&meta_path, serde_json::to_vec(&m).unwrap()).unwrap();

    let p = explain(dir.path(), plan::TargetSpec::AfterSeq(150)).await;
    assert!(
        !p.is_sound(),
        "a plan missing a referenced artifact must refuse"
    );
    assert!(
        refusal_invariants(&p).contains(&"I10"),
        "the refusal must NAME I10, got {:?}",
        p.refusals
    );
    assert!(
        p.refusals.iter().any(|r| r.detail.contains("base.bin")),
        "the refusal must name the artifact: {:?}",
        p.refusals
    );
}

/// A TARGET ABOVE THE SHIPPED HIGHWATER CANNOT BE RESTORED TO.
#[tokio::test]
async fn mp103_a_target_above_the_highwater_refuses() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    let p = explain(dir.path(), plan::TargetSpec::AfterSeq(500)).await;
    assert!(!p.is_sound());
    let d = format!("{:?}", p.refusals);
    assert!(
        d.contains("500") && d.contains("200"),
        "the refusal must name both the target and the highwater: {d}"
    );
}

/// A TIMESTAMP TARGET REFUSES RATHER THAN APPROXIMATING UNDER AN EXACT LABEL.
///
/// Both regimes refuse, for DIFFERENT stated reasons, and the difference is the
/// deliverable: one says the answer exists but this reader cannot compute it,
/// the other says no exact answer exists at all.
#[tokio::test]
async fn mp103_a_timestamp_target_says_which_kind_of_no_it_is() {
    // Exact regime: the frontier is below the highwater, so an exact answer
    // exists and this reader cannot produce it.
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write_guarantees(
        dir.path(),
        &serde_json::json!({"schema_version": 1, "exact_timestamp_history_from_seq": 50}),
    );
    let p = explain(
        dir.path(),
        plan::TargetSpec::At("2026-09-03T00:00:00Z".into()),
    )
    .await;
    assert!(!p.is_sound());
    assert_eq!(p.target_seq, None, "no seq may be invented for a timestamp");
    assert_eq!(
        p.resolution,
        plan::Resolution::TimestampExactUnavailable {
            frontier_from_seq: 50
        }
    );
    let why = &p.refusals[0].detail;
    assert!(
        why.contains("names") && why.contains("--after-seq"),
        "the refusal must say why this reader cannot resolve it AND what to do \
         instead, or it is a dead end rather than a redirect: {why}"
    );

    // Legacy regime: no exact answer exists at any granularity.
    let dir2 = tempfile::tempdir().unwrap();
    healthy(dir2.path());
    let p2 = explain(
        dir2.path(),
        plan::TargetSpec::At("2026-09-03T00:00:00Z".into()),
    )
    .await;
    assert!(!p2.is_sound());
    assert_eq!(
        p2.resolution,
        plan::Resolution::TimestampLegacyApproximate { frontier: None },
        "with no frontier recorded the answer is legacy, NOT exact"
    );
    assert_ne!(
        p.refusals[0].detail, p2.refusals[0].detail,
        "the two refusals must say different things: 'I cannot compute the exact \
         answer' and 'no exact answer exists' lead an operator to different \
         next steps"
    );
}

/// A ZERO FRONTIER IS REFUSED AT THE PLAN LEVEL, not silently believed.
#[tokio::test]
async fn mp103_a_zero_frontier_stops_the_plan_rather_than_promising_exactness() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write_guarantees(
        dir.path(),
        &serde_json::json!({"schema_version": 1, "exact_history_from_seq": 0}),
    );
    let ds = Dataset::local(dir.path().to_str().unwrap(), NS, SHARD).unwrap();
    let err = plan::build(&ds, &plan::TargetSpec::AfterSeq(150))
        .await
        .expect_err("a zero frontier must stop the plan");
    assert!(
        err.to_string().contains("exact_history_from_seq"),
        "the error must name the field: {err}"
    );
}

/// The pure coverage helper, exercised directly on the boundary cases the
/// fixtures cannot easily reach.
#[test]
fn mp103_coverage_distinguishes_unmeasured_from_covered() {
    use std::collections::BTreeMap;
    let segs = vec![10u64, 30];
    let mut sc = BTreeMap::new();
    sc.insert(10u64, 19u64);
    sc.insert(30u64, 40u64);

    // Sidecars present: the hole between 19 and 30 is VISIBLE.
    let c = plan::coverage(&segs, &sc, true, 10, 40);
    assert_eq!(c.holes, vec![(20, 29)]);
    assert!(c.interior_measured);

    // Drop a sidecar with readiness stamped: the span is UNMEASURED, and the
    // inferred coverage must not be reported as covered.
    let mut partial = BTreeMap::new();
    partial.insert(30u64, 40u64);
    let c2 = plan::coverage(&segs, &partial, true, 10, 40);
    assert!(
        !c2.interior_measured,
        "a missing sidecar after readiness means the interior cannot be measured, \
         and an inferred span must not read as covered"
    );

    // Same missing sidecar BEFORE readiness: the backfill is still running, so
    // inference is the best available answer rather than a defect.
    let c3 = plan::coverage(&segs, &partial, false, 10, 40);
    assert!(
        c3.interior_measured,
        "before readiness an un-sidecared segment is backlog, not a measurement \
         failure; refusing here would block PITR on every pre-backfill shard"
    );
}

/// The `HistoryGuarantees` type is re-exported and usable by a caller, which is
/// what makes the cross-crate agreement test in shard-rs possible.
#[test]
fn mp103_guarantees_type_is_reachable_from_outside() {
    let g = HistoryGuarantees {
        schema_version: 1,
        exact_history_from_seq: Some(7),
        ..Default::default()
    };
    assert!(g.data_plane_exact_at(7));
    assert!(!g.data_plane_exact_at(6));
}

// `mvs snapshots`.

use msf_read::snapshots;

/// THE DISTINCTION THIS VERB EXISTS FOR: a generation that was WRITTEN is not a
/// generation that was COMMITTED, and only the second is a restore target.
///
/// A writer that dies mid-publish leaves the `gen/` directory and no chain
/// entry. Listing directories would show it as restorable. This test seeds
/// exactly that state alongside a real one, so an implementation that lists
/// directories passes nothing.
#[tokio::test]
async fn mp103_snapshots_separates_committed_generations_from_abandoned_writes() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    generation_rooted(dir.path(), "g-00000000000000000150-boot1", 150);
    // An abandoned write: the directory exists, no chain entry names it.
    write(
        dir.path(),
        &format!("snapshots/{NS}/{SHARD}/gen/g-00000000000000000160-boot2/meta.json"),
        b"{}",
    );

    let ds = Dataset::local(dir.path().to_str().unwrap(), NS, SHARD).unwrap();
    let s = snapshots::read(&ds).await.unwrap();

    let committed: Vec<&snapshots::Generation> =
        s.generations.iter().filter(|g| g.committed).collect();
    let abandoned: Vec<&snapshots::Generation> =
        s.generations.iter().filter(|g| !g.committed).collect();

    assert_eq!(committed.len(), 1, "got {:?}", s.generations);
    assert_eq!(committed[0].gen_id, "g-00000000000000000150-boot1");
    assert!(
        committed[0].is_head,
        "the only committed generation is the head"
    );

    assert_eq!(
        abandoned.len(),
        1,
        "the abandoned write must be REPORTED, not hidden: an operator looking for \
         why a restore target is missing needs to see the directory exists. Got {:?}",
        s.generations
    );
    assert_eq!(abandoned[0].gen_id, "g-00000000000000000160-boot2");
    assert!(!abandoned[0].is_head);
    assert_eq!(
        abandoned[0].seq,
        Some(160),
        "the seq is readable from the directory name even with no chain entry, and \
         it is what tells an operator WHEN the abandoned write happened"
    );

    let out = snapshots::render(&s);
    assert!(
        out.contains("not a restore target"),
        "the rendered form must say an uncommitted generation is not restorable, or \
         an operator reads the two rows as equivalent:\n{out}"
    );
}

/// The head is the maximum by (epoch, seq), EPOCH FIRST. A deposed writer's
/// higher seq under a stale epoch must lose, which is the case a plain seq sort
/// gets backwards.
#[tokio::test]
async fn mp103_snapshots_orders_the_head_by_epoch_before_seq() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    // Epoch 2 seq 100 (current owner) versus epoch 1 seq 999 (deposed writer
    // that got further). The head is the FORMER.
    for (epoch, seq, gen) in [
        (1u64, 999u64, "g-00000000000000000999-deposed"),
        (2, 100, "g-00000000000000000100-current"),
    ] {
        write(
            dir.path(),
            &format!(
                "snapshots/{NS}/{SHARD}/commits/{:020}-{:020}.json",
                epoch, seq
            ),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 1, "generation": gen, "version": seq
            }))
            .unwrap()
            .as_slice(),
        );
    }
    let ds = Dataset::local(dir.path().to_str().unwrap(), NS, SHARD).unwrap();
    let s = snapshots::read(&ds).await.unwrap();
    let head: Vec<&snapshots::Generation> = s.generations.iter().filter(|g| g.is_head).collect();
    assert_eq!(head.len(), 1, "exactly one head: {:?}", s.generations);
    assert_eq!(
        head[0].gen_id, "g-00000000000000000100-current",
        "the head must be the highest EPOCH, not the highest seq. A deposed writer \
         reaching a higher seq under a stale epoch is precisely the split-brain \
         case the chain ordering exists to resolve"
    );
}

/// An unreadable chain entry is a finding, not an absence. Collapsing it into
/// "no generations" would let corruption read as a pre-cutover dataset.
#[tokio::test]
async fn mp103_snapshots_reports_an_unreadable_chain_entry_rather_than_dropping_it() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    generation_rooted(dir.path(), "g-00000000000000000150-boot1", 150);
    // CONTROL: clean before the corruption.
    let ds = Dataset::local(dir.path().to_str().unwrap(), NS, SHARD).unwrap();
    let clean = snapshots::read(&ds).await.unwrap();
    assert!(clean.unreadable_entries.is_empty(), "{:?}", clean);

    // A chain entry whose NAME parses and whose BODY names no generation.
    write(
        dir.path(),
        &format!(
            "snapshots/{NS}/{SHARD}/commits/{:020}-{:020}.json",
            1u64, 151u64
        ),
        b"{\"schema_version\":1}",
    );
    let s = snapshots::read(&ds).await.unwrap();
    assert_eq!(
        s.unreadable_entries.len(),
        1,
        "an entry that names nothing must be reported: {:?}",
        s
    );
    let out = snapshots::render(&s);
    assert!(
        out.contains("not trustworthy"),
        "the render must say the ORDERING is in doubt, not merely that an entry is \
         odd, because the head shown above it may be wrong:\n{out}"
    );
}

// `mvs history` ordering.
//
// THIS TEST EXISTS BECAUSE A MUTATION SURVIVED. Replacing `sort_by_key(|e| e.seq)`
// with `sort_by_key(|e| e.occurred_at.unwrap_or(0))` passed the round-trip against
// the real writer, and it passed for a reason that will stop being true: the
// writer emits v1 today (`MVS_WAL_ENTRY_V2_WRITES` is off by default), so every
// entry's `occurred_at` is `None`, every key collapses to 0, and a stable sort
// preserves the order it was already in.
//
// So the defect is latent and armed by a deploy rather than by a code change: the
// day v2 writes turn on, `mvs history` would reorder a history the shard applied
// in seq order, and no test on the real writer's output could have caught it.
// MSF-SPEC 3.5.1 states the reason directly — `occurred_at` is NOT ordering, and a
// clock step can make it locally non-monotonic.

use msf_read::format::wal_entry;
use msf_read::history;

/// Frame one entry per the spec's pinned table (§3.5.1). Hand-rolled HERE and
/// nowhere else: the round-trip in shard-rs is what proves this table matches
/// the writer, and this file's job is the logic above it.
fn frame_v2(seq: u64, occurred_at: Option<u64>, op_name: &str, point: &str) -> Vec<u8> {
    let op = rmpv::Value::Map(vec![(
        rmpv::Value::from(op_name),
        rmpv::Value::Map(vec![(
            rmpv::Value::from("point_id"),
            rmpv::Value::from(point),
        )]),
    )]);
    let entry = rmpv::Value::Array(vec![
        rmpv::Value::from(2u8),
        rmpv::Value::from(seq),
        match occurred_at {
            Some(t) => rmpv::Value::from(t),
            None => rmpv::Value::Nil,
        },
        op,
    ]);
    let mut body = Vec::new();
    rmpv::encode::write_value(&mut body, &entry).unwrap();
    let mut f = Vec::new();
    f.extend_from_slice(&((body.len() as u32) | 0x8000_0000).to_le_bytes());
    f.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    f.extend_from_slice(&body);
    f
}

#[tokio::test]
async fn mp103_history_orders_by_seq_even_when_occurred_at_disagrees() {
    let dir = tempfile::tempdir().unwrap();
    // A CLOCK STEP: seq 1,2,3 with occurred_at DESCENDING. Ordering by the
    // timestamp would return 3,2,1, which is a history the shard never applied.
    let mut seg = Vec::new();
    seg.extend_from_slice(&frame_v2(1, Some(3_000), "Delete", "p"));
    seg.extend_from_slice(&frame_v2(2, Some(2_000), "Delete", "p"));
    seg.extend_from_slice(&frame_v2(3, Some(1_000), "Delete", "p"));
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000001.wal"),
        &seg,
    );
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/highwater.json"),
        serde_json::to_vec(&serde_json::json!({"highwater": 3}))
            .unwrap()
            .as_slice(),
    );

    let ds = Dataset::local(dir.path().to_str().unwrap(), NS, SHARD).unwrap();
    let h = history::read(&ds, &history::Filter::default())
        .await
        .unwrap();

    // CONTROL: the fixture really does carry a disagreeing timestamp order, so a
    // pass below is about the SORT and not about the fixture being monotonic.
    assert_eq!(
        h.entries
            .iter()
            .map(|e| e.occurred_at.unwrap())
            .collect::<Vec<u64>>(),
        vec![3_000, 2_000, 1_000],
        "control: occurred_at must be DESCENDING here, or this test cannot \
         distinguish the two sort keys"
    );
    assert_eq!(
        h.entries.iter().map(|e| e.seq).collect::<Vec<u64>>(),
        vec![1, 2, 3],
        "seq is authoritative always (MSF-SPEC 3.5.1). Ordering on occurred_at \
         would return a history the shard never applied, and a clock step is a \
         stated behaviour rather than a bug to smooth over"
    );
}

/// A v2 entry decoded from the same fixture shape must carry its timestamp. This
/// is the leg that makes the ordering test above meaningful rather than
/// accidentally green on three `None`s.
#[test]
fn mp103_a_v2_entry_carries_its_occurred_at() {
    let f = frame_v2(7, Some(1_756_000_000_123), "Delete", "p");
    let seg = wal_entry::parse_segment(&f).unwrap();
    assert_eq!(seg.entries.len(), 1);
    assert_eq!(seg.entries[0].occurred_at, Some(1_756_000_000_123));
    assert_eq!(seg.entries[0].version, Some(2));
}

// I10 reaches the artifacts a control op names.
//
// A codebook named by `SetCodebook` appears in NO manifest and NO meta. It is
// reachable from the WAL and from nowhere else, so a validator whose root set
// stops at `meta` reports a healthy tree while the artifact a retained restore
// point needs sits unprotected. The failure surfaces much later, as a restore
// that replays cleanly and then cannot serve.
//
// shard-rs's janitor already reaches these. This is the STANDALONE validator,
// which is the one CI and customers run and the one that answers when the shard
// itself is the suspect.

fn set_codebook_segment(seq: u64, hash: &str) -> Vec<u8> {
    let op = rmpv::Value::Map(vec![(
        rmpv::Value::from("SetCodebook"),
        rmpv::Value::Map(vec![
            (
                rmpv::Value::from("index_name"),
                rmpv::Value::from("default"),
            ),
            (rmpv::Value::from("codebook_hash"), rmpv::Value::from(hash)),
        ]),
    )]);
    let entry = rmpv::Value::Array(vec![
        rmpv::Value::from(2u8),
        rmpv::Value::from(seq),
        rmpv::Value::Nil,
        op,
    ]);
    let mut body = Vec::new();
    rmpv::encode::write_value(&mut body, &entry).unwrap();
    let mut f = Vec::new();
    f.extend_from_slice(&((body.len() as u32) | 0x8000_0000).to_le_bytes());
    f.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    f.extend_from_slice(&body);
    f
}

#[tokio::test]
async fn mp105_i10_reaches_a_codebook_named_only_by_a_wal_control_op() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());

    // CONTROL: before the control op exists, I10 has nothing to reach and says
    // so, which is a different answer from everything-reachable.
    let before = check(dir.path()).await;
    assert_eq!(
        verdict(&before, "I10"),
        fsck::Verdict::CouldNotMeasure,
        "control: {}",
        detail(&before, "I10")
    );

    let codebook = b"a codebook's exact bytes, no envelope".to_vec();
    let hex = sha256_hex(&codebook);
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000090.wal"),
        &set_codebook_segment(95, &hex),
    );
    write(
        dir.path(),
        &format!("artifacts/{NS}/{SHARD}/sha256/{hex}"),
        &codebook,
    );

    let ok = check(dir.path()).await;
    assert_eq!(
        verdict(&ok, "I10"),
        fsck::Verdict::Pass,
        "a present artifact whose bytes hash to their own key must PASS: {}",
        detail(&ok, "I10")
    );

    // THE ARTIFACT REMOVED. The manifest and meta are untouched, so this is
    // exactly the failure a meta-only root set cannot see.
    std::fs::remove_file(
        dir.path()
            .join(format!("artifacts/{NS}/{SHARD}/sha256/{hex}")),
    )
    .unwrap();
    let gone = check(dir.path()).await;
    assert_eq!(
        verdict(&gone, "I10"),
        fsck::Verdict::Fail,
        "a codebook a retained restore point still references must not go missing \
         quietly: {}",
        detail(&gone, "I10")
    );
    assert!(
        detail(&gone, "I10").contains(&hex),
        "the finding must name the artifact: {}",
        detail(&gone, "I10")
    );
}

/// A PRESENT ARTIFACT WHOSE BYTES DO NOT HASH TO ITS KEY is worse than a missing
/// one, because it restores without complaint. MSF-SPEC 3.8: the bytes ARE the
/// artifact, so verification is sha256(object) == key == reference.
#[tokio::test]
async fn mp105_i10_fails_a_codebook_whose_bytes_do_not_hash_to_its_own_key() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    let hex = sha256_hex(b"the bytes that were promised");
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000090.wal"),
        &set_codebook_segment(95, &hex),
    );
    // Present at the right key, holding the WRONG bytes.
    write(
        dir.path(),
        &format!("artifacts/{NS}/{SHARD}/sha256/{hex}"),
        b"different bytes entirely",
    );

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I10")
    );
    assert!(
        detail(&r, "I10").to_lowercase().contains("hash"),
        "the finding must say the failure is INTEGRITY rather than existence, \
         because the remedies differ: {}",
        detail(&r, "I10")
    );
}

/// A MALFORMED REFERENCE IS NEVER NORMALISED. 3.8 makes references lowercase-only
/// and says an uppercase one is unplaceable exactly like wrong-length hex. A
/// reader that lowercases mints a SECOND key for the same bytes, and then a sweep
/// deletes the copy nobody is holding.
#[tokio::test]
async fn mp105_an_uppercase_reference_is_malformed_rather_than_normalised() {
    let codebook = b"bytes".to_vec();
    let lower = sha256_hex(&codebook);
    let upper = lower.to_uppercase();

    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000090.wal"),
        &set_codebook_segment(95, &upper),
    );
    // The artifact IS present at its true lowercase key. A normalising reader
    // would find it and pass, which is the wrong answer: the reference is
    // malformed and the writer that emitted it is the bug.
    write(
        dir.path(),
        &format!("artifacts/{NS}/{SHARD}/sha256/{lower}"),
        &codebook,
    );

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Fail,
        "an uppercase reference must be refused even when the artifact is present \
         at its lowercase key, or the reader has silently accepted two spellings \
         of one key: {}",
        detail(&r, "I10")
    );
    assert!(
        detail(&r, "I10").contains("lowercase"),
        "the finding must name the rule: {}",
        detail(&r, "I10")
    );
}

/// AN UNDECODABLE SEGMENT IS NOT AN EMPTY ONE. Treating it as empty drops every
/// reference it held from the root set, so I10 would report a clean bill of
/// health for a graph it could not read.
#[tokio::test]
async fn mp105_an_undecodable_segment_fails_i10_rather_than_reading_as_no_references() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());
    // A frame that CLAIMS to be complete and whose CRC does not match.
    let mut seg = set_codebook_segment(95, &sha256_hex(b"x"));
    let n = seg.len();
    seg[n - 1] ^= 0xFF;
    write(
        dir.path(),
        &format!("wal/{NS}/{SHARD}/0000000090.wal"),
        &seg,
    );

    let r = check(dir.path()).await;
    assert_eq!(
        verdict(&r, "I10"),
        fsck::Verdict::Fail,
        "an unreadable segment must not read as 'no references': {}",
        detail(&r, "I10")
    );
    assert!(
        detail(&r, "I10").contains("root set"),
        "the finding must say WHY it matters: the root set is incomplete, so every \
         answer below it is clean in the same direction: {}",
        detail(&r, "I10")
    );
}

/// the restore planner / the anchor-ageing rule — A TARGET BELOW THE FLOOR MUST REFUSE.
///
/// THIS TEST EXISTS BECAUSE THE SHIPPED CODE SAID SOUND. Measured 2026-09-04 on
/// the real binary: `explain --after-seq 5` against a tree whose floor is 101
/// printed `replay span 101..=5 over 0 segment(s)`, `I5 interior covered`, and
/// `plan is SOUND`. The span is INVERTED, so it holds no seqs, so the coverage
/// walk finds no holes, so every check passes over a range that does not exist.
///
/// It is the shape MVS-PITR-DESIGN's anchor-ageing rule predicts. A stamped
/// (history_id, seq) is resolvable only while retention holds its window, and
/// platform-snapshot retention can outlive the PITR window, so a snapshot's
/// anchor stops being restorable with NOTHING ELSE CHANGING. A planner reporting
/// SOUND there promises exactness it can no longer deliver, and the caller cannot
/// tell.
#[tokio::test]
async fn mp103_a_target_below_the_replay_floor_refuses_as_aged_out() {
    let dir = tempfile::tempdir().unwrap();
    healthy(dir.path());

    // CONTROL FIRST: a target INSIDE the window is sound, so the refusal below is
    // about the floor rather than about a fixture that refuses everything.
    let inside = explain(dir.path(), plan::TargetSpec::AfterSeq(150)).await;
    assert!(inside.is_sound(), "control: {:?}", inside.refusals);

    // healthy() sets last_compacted_seq = 100, so the floor is 101.
    let below = explain(dir.path(), plan::TargetSpec::AfterSeq(5)).await;
    assert!(
        !below.is_sound(),
        "a target below the replay floor must REFUSE; the WAL that would reach it \
         was collected. Got {below:?}"
    );
    let detail = format!("{:?}", below.refusals);
    assert!(
        detail.contains("101"),
        "the refusal must name the floor, so an operator learns the oldest \
         recoverable seq rather than only that their target failed: {detail}"
    );
    assert!(
        detail.contains("AGED OUT"),
        "and it must name the ageing case, because a stamped anchor that was valid \
         when written is the way most callers will arrive here: {detail}"
    );

    // THE SERIALIZED PLAN MUST NOT CLAIM COVERAGE OVER AN INVERTED SPAN. The
    // refusal alone is not enough: `wal` is part of the JSON a caller may read,
    // and a WalCoverage with no holes over a range with no seqs reads as covered.
    assert!(
        below.wal.is_none(),
        "an inverted span must not produce a coverage record at all: {:?}",
        below.wal
    );
    // CONTROL for that assertion: the sound plan DOES carry one.
    assert!(inside.wal.is_some());
}

// ── MSF-SPEC 3.10: I14 member digests ───────────────────────────────────────

const LATEST: &str = "snapshots/default/s0/latest";

/// Rewrite every sealed member of `healthy()` without its footer: the shape of
/// a tree written before § 3.10, or with the writer's switch off.
fn unfooted(root: &Path) {
    write(
        root,
        &format!("{LATEST}/indexes/embedding/manifest.bin"),
        &manifest_bytes(Some(vec!["000000.bin".into()]), Some(1), 4),
    );
    write(
        root,
        &format!("{LATEST}/indexes/embedding/partitions/000000.bin"),
        &partition_blob(0, 4, &["p1", "p2"], &[], true),
    );
    write(root, &format!("{LATEST}/payloads.bin"), b"\x80");
}

fn metric_offset() -> usize {
    let m = manifest_bytes(Some(vec!["000000.bin".into()]), Some(1), 4);
    let at = m.windows(6).position(|w| w == b"cosine").unwrap();
    at + 5
}

fn flip(root: &Path, rel: &str, at: usize) {
    let p = root.join(rel);
    let mut b = std::fs::read(&p).unwrap();
    b[at] ^= 0x01;
    std::fs::write(&p, b).unwrap();
}

#[tokio::test]
async fn i14_passes_when_every_footed_member_verifies() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I14"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I14")
    );
    assert!(
        detail(&r, "I14").starts_with("3 of 3"),
        "{}",
        detail(&r, "I14")
    );
}

/// A tree written before the footer existed must still read, and every other
/// invariant must conclude exactly as it does on the footed tree. I14 itself is
/// UNMEASURED there, never a pass.
#[tokio::test]
async fn a_tree_without_footers_reads_and_i14_is_unmeasured_not_clean() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    unfooted(d.path());
    let r = check(d.path()).await;
    assert_eq!(r.failed(), 0, "{:#?}", r.findings);
    assert_eq!(
        verdict(&r, "I1"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I1")
    );
    assert_eq!(
        verdict(&r, "I3"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I3")
    );
    assert_eq!(
        verdict(&r, "I14"),
        fsck::Verdict::CouldNotMeasure,
        "{}",
        detail(&r, "I14")
    );
}

/// A bit flipped inside a member's body fails I14 naming that member, and ONLY
/// I14: the body still parses, so the rest of the report keeps its answers.
#[tokio::test]
async fn i14_fails_naming_the_member_whose_bytes_changed() {
    for (rel, at) in [
        (
            format!("{LATEST}/indexes/embedding/partitions/000000.bin"),
            17usize,
        ),
        // Inside the metric string, so the header still parses: a flip that
        // broke the JSON would stop the run before any invariant reported.
        (
            format!("{LATEST}/indexes/embedding/manifest.bin"),
            metric_offset(),
        ),
        (format!("{LATEST}/payloads.bin"), 0usize),
    ] {
        let d = tempfile::tempdir().unwrap();
        healthy(d.path());
        flip(d.path(), &rel, at);
        let r = check(d.path()).await;
        assert_eq!(
            verdict(&r, "I14"),
            fsck::Verdict::Fail,
            "{rel}: {}",
            detail(&r, "I14")
        );
        assert!(
            detail(&r, "I14").contains(&rel),
            "{rel}: {}",
            detail(&r, "I14")
        );
        assert_eq!(r.failed(), 1, "{rel}: only I14 may fail: {:#?}", r.findings);
    }
}

/// The footer is stripped BEFORE the § 3.4 trailing-bytes rule runs, so a
/// footed blob is not mistaken for an unknown layout. Bytes past the last
/// section that are NOT a footer are still refused, which is the other test.
#[test]
fn a_footed_partition_blob_parses_and_its_body_is_the_blob() {
    let blob = partition_blob(0, 4, &["p1", "p2"], &[], true);
    let sealed = seal(&blob);
    msf_read::format::partition::parse(&sealed)
        .expect_err("the raw parser sees a footer as trailing bytes");
    let opened = msf_read::format::digest::open(&sealed);
    assert_eq!(
        opened.verdict,
        msf_read::format::digest::DigestVerdict::Verified
    );
    assert_eq!(opened.body, blob.as_slice());
    let p = msf_read::format::partition::parse(opened.body).unwrap();
    assert_eq!(p.point_ids, vec!["p1".to_string(), "p2".to_string()]);
}

/// `dump` reads footed blobs, and refuses to print rows from one whose footer
/// does not verify.
#[tokio::test]
async fn dump_reads_footed_blobs_and_refuses_a_damaged_one() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let ds = Dataset::local(d.path().to_str().unwrap(), NS, SHARD).unwrap();
    let mut out = Vec::new();
    let rows = msf_read::inspect::dump_jsonl(&ds, "embedding", &mut out)
        .await
        .unwrap();
    assert_eq!(rows, 2);

    let rel = format!("{LATEST}/indexes/embedding/partitions/000000.bin");
    flip(d.path(), &rel, 17);
    let err = msf_read::inspect::dump_jsonl(&ds, "embedding", &mut Vec::new())
        .await
        .unwrap_err();
    assert!(err.to_string().contains(&rel), "{err}");
}

/// I15: a point live in two partitions the manifest names fails, naming it.
#[tokio::test]
async fn i15_catches_a_point_live_in_two_manifest_partitions() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let snap = format!("snapshots/{NS}/{SHARD}/latest");
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/manifest.bin"),
        &seal(&manifest_bytes(
            Some(vec!["000000.bin".into(), "000001.bin".into()]),
            Some(2),
            4,
        )),
    );
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/partitions/000001.bin"),
        &seal(&partition_blob(1, 4, &["p2", "p3"], &[], true)),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I15"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I15")
    );
    assert!(
        detail(&r, "I15").contains("1 of 3 live point(s)"),
        "{}",
        detail(&r, "I15")
    );
    assert!(
        detail(&r, "I15").contains("p2 in [0, 1]"),
        "{}",
        detail(&r, "I15")
    );
}

/// I15: a deleted row is not a home, so a re-homed point passes.
#[tokio::test]
async fn i15_does_not_count_a_deleted_row_as_a_home() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let snap = format!("snapshots/{NS}/{SHARD}/latest");
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/manifest.bin"),
        &seal(&manifest_bytes(
            Some(vec!["000000.bin".into(), "000001.bin".into()]),
            Some(2),
            4,
        )),
    );
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/partitions/000001.bin"),
        &seal(&partition_blob(1, 4, &["p2", "p3"], &[0], true)),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I15"),
        fsck::Verdict::Pass,
        "{}",
        detail(&r, "I15")
    );
}

/// I15: a point whose only live row is in an orphan blob fails, naming the blob.
#[tokio::test]
async fn i15_catches_a_point_live_only_in_an_orphan_blob() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let snap = format!("snapshots/{NS}/{SHARD}/latest");
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/partitions/000007.bin"),
        &seal(&partition_blob(7, 4, &["p1", "lost"], &[], true)),
    );
    let r = check(d.path()).await;
    assert_eq!(
        verdict(&r, "I15"),
        fsck::Verdict::Fail,
        "{}",
        detail(&r, "I15")
    );
    let d15 = detail(&r, "I15");
    assert!(d15.contains("1 point(s) are live only in blobs"), "{d15}");
    assert!(d15.contains("lost in [7]"), "{d15}");
    assert!(!d15.contains("more than one live row"), "{d15}");
}

/// `mvs homes` reaches the same verdict as I15 through its streaming path.
#[tokio::test]
async fn homes_scan_reports_the_multi_homed_point_per_index() {
    let d = tempfile::tempdir().unwrap();
    healthy(d.path());
    let snap = format!("snapshots/{NS}/{SHARD}/latest");
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/manifest.bin"),
        &seal(&manifest_bytes(
            Some(vec!["000000.bin".into(), "000001.bin".into()]),
            Some(2),
            4,
        )),
    );
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/partitions/000001.bin"),
        &seal(&partition_blob(1, 4, &["p2", "p3"], &[], true)),
    );
    write(
        d.path(),
        &format!("{snap}/indexes/embedding/partitions/000009.bin"),
        &seal(&partition_blob(9, 4, &["gone"], &[], true)),
    );
    let ds = Dataset::local(d.path().to_str().unwrap(), NS, SHARD).unwrap();
    let mut lines = Vec::new();
    let (n, failing, unmeasured) = msf_read::homes::scan(ds, None, 4, 2, |r| {
        lines.push(serde_json::to_value(r).unwrap())
    })
    .await
    .unwrap();
    assert_eq!((n, failing, unmeasured), (1, 1, 0));
    let r = &lines[0];
    assert_eq!(r["index"], "embedding");
    assert_eq!(r["verdict"], "fail");
    assert_eq!(r["live_points"], 3);
    assert_eq!(r["multi_homed"], 1);
    assert_eq!(r["multi_rows"], 2);
    assert_eq!(r["orphan_only"], 1);
    assert_eq!(r["blobs_present"], 3);
}
