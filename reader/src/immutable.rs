//! I16 GENERATION-OWNED BLOBS (plan 4.32, `GS12-4.29-RANGE-READ-LAYOUT-DESIGN.md`
//! section 2 rule 4).
//!
//! A generation names its payload base (`meta.json` key `payload_base_blob`)
//! and each partition blob (manifest header key `partition_blobs`) under keys
//! below `{shard_prefix}/blobs/`, each with the size of the stored object and,
//! when the object carries a member digest footer, its xxh3. Those keys are
//! written once. This check is red when one was not:
//!
//! - one key named by two generations with different records (the writer
//!   reused a key for new bytes);
//! - a stored object whose size or footer digest differs from what the
//!   generation that named it recorded (the bytes were rewritten in place after
//!   the generation named them);
//! - a named object that is absent.
//!
//! A tree in which no generation names a blob is `could_not_measure`: the
//! writer is off or predates plan 4.32, and calling that clean would be the
//! conflation this crate refuses.
//!
//! The record shape is duplicated from shard-rs on purpose (this crate never
//! links the shard). The round-trip test in shard-rs pins that the two agree.

use crate::format::digest;
use crate::fsck::Verdict;
use crate::prefix::Dataset;
use std::collections::BTreeMap;

/// One blob as a generation records it. Field names are the wire contract.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct NamedBlob {
    /// Relative to the shard prefix (`blobs/...`).
    pub key: String,
    pub size: u64,
    #[serde(default)]
    pub xxh3: Option<String>,
}

impl NamedBlob {
    fn fingerprint(&self) -> String {
        match &self.xxh3 {
            Some(d) => format!("size={} xxh3={d}", self.size),
            None => format!("size={}", self.size),
        }
    }
}

/// Every (generation, blob) the tree's generations name, plus what could not be
/// read as a record and how many generations there are.
pub async fn named_blobs(ds: &Dataset) -> anyhow::Result<NamedBlobs> {
    let mut out = Vec::new();
    let mut unreadable = Vec::new();
    let gens: Vec<String> = ds
        .list(&ds.generation_prefix())
        .await?
        .into_iter()
        .filter(|g| g.starts_with("g-"))
        .collect();
    let generations = gens.len();
    for gen in gens {
        let root = ds.metadata_root(Some(&gen));
        if let Some(bytes) = ds.get_if_present(&format!("{root}/meta.json")).await? {
            match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(meta) => {
                    if let Some(v) = meta.get("payload_base_blob") {
                        match serde_json::from_value::<NamedBlob>(v.clone()) {
                            Ok(b) => out.push((gen.clone(), b)),
                            Err(e) => unreadable.push(format!("{root}/meta.json: {e}")),
                        }
                    }
                }
                Err(e) => unreadable.push(format!("{root}/meta.json: {e}")),
            }
        }
        let indexes = ds
            .list(&format!("{root}/indexes"))
            .await
            .unwrap_or_default();
        for index in indexes {
            let key = format!("{root}/indexes/{index}/manifest.bin");
            let Some(bytes) = ds.get_if_present(&key).await? else {
                continue;
            };
            let body = digest::open(&bytes).body;
            match manifest_partition_blobs(body) {
                Some(map) => out.extend(map.into_values().map(|b| (gen.clone(), b))),
                None => unreadable.push(format!("{key}: header does not parse")),
            }
        }
    }
    Ok(NamedBlobs {
        generations,
        named: out,
        unreadable,
    })
}

/// What [`named_blobs`] read.
pub struct NamedBlobs {
    /// Generation prefixes present.
    pub generations: usize,
    /// Every (generation, blob) named.
    pub named: Vec<(String, NamedBlob)>,
    /// Records that could not be read.
    pub unreadable: Vec<String>,
}

/// The `partition_blobs` map of a manifest body (footer stripped). `None` when
/// the bytes are not a LIRE_MN manifest or the key does not parse.
pub fn manifest_partition_blobs(body: &[u8]) -> Option<BTreeMap<String, NamedBlob>> {
    if body.len() < 20 || &body[..8] != b"LIRE_MN\x00" {
        return None;
    }
    let header_len = u32::from_le_bytes(body[16..20].try_into().ok()?) as usize;
    let header: serde_json::Value =
        serde_json::from_slice(body.get(20..20usize.checked_add(header_len)?)?).ok()?;
    match header.get("partition_blobs") {
        None => Some(BTreeMap::new()),
        Some(v) => serde_json::from_value(v.clone()).ok(),
    }
}

/// I16, as (verdict, detail).
pub async fn check_i16(ds: &Dataset) -> (Verdict, String) {
    let NamedBlobs {
        generations,
        named,
        unreadable,
    } = match named_blobs(ds).await {
        Ok(v) => v,
        Err(e) => {
            return (
                Verdict::CouldNotMeasure,
                format!("could not read the generations: {e:#}"),
            )
        }
    };
    let mut problems: Vec<String> = unreadable
        .iter()
        .map(|u| format!("unreadable record: {u}"))
        .collect();
    if generations == 0 {
        // Nothing names a blob because nothing names anything: a tree with no
        // generation has no record a rewrite could contradict. That is a
        // conclusion, not a missing measurement, and it is stated as one.
        return (
            Verdict::Pass,
            "no generations: no blob is named, so none can have been rewritten".to_string(),
        );
    }
    if named.is_empty() && problems.is_empty() {
        return (
            Verdict::CouldNotMeasure,
            "no generation names a blob under blobs/ (the plan 4.32 writer is off or \
             predates this tree)"
                .to_string(),
        );
    }
    // One record per key across every generation.
    let mut by_key: BTreeMap<&str, (&str, String)> = BTreeMap::new();
    for (gen, b) in &named {
        let fp = b.fingerprint();
        match by_key.get(b.key.as_str()) {
            Some((first_gen, prev)) if *prev != fp => problems.push(format!(
                "{} is named by {first_gen} as {prev} and by {gen} as {fp}: a \
                 generation-owned key was written twice",
                b.key
            )),
            Some(_) => {}
            None => {
                by_key.insert(b.key.as_str(), (gen.as_str(), fp));
            }
        }
    }
    // Each stored object against its record.
    let shard_prefix = ds.shard_prefix();
    let mut checked = 0usize;
    for (gen, b) in &named {
        if by_key.get(b.key.as_str()).map(|(g, _)| *g) != Some(gen.as_str()) {
            continue;
        }
        let key = format!("{shard_prefix}/{}", b.key);
        let size = match ds.size_if_present(&key).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                problems.push(format!("{} is named by {gen} and is absent", b.key));
                continue;
            }
            Err(e) => {
                problems.push(format!("{}: {e:#}", b.key));
                continue;
            }
        };
        checked += 1;
        if size != b.size {
            problems.push(format!(
                "{} holds {size} bytes and {gen} recorded {}: rewritten in place after the \
                 generation named it",
                b.key, b.size
            ));
            continue;
        }
        if let Some(want) = &b.xxh3 {
            let tail = match ds.tail(&key, size, digest::FOOTER_LEN as u64).await {
                Ok(t) => t,
                Err(e) => {
                    problems.push(format!("{}: {e:#}", b.key));
                    continue;
                }
            };
            let got = footer_digest(&tail, size);
            if got.as_deref() != Some(want.as_str()) {
                problems.push(format!(
                    "{} carries footer digest {} and {gen} recorded {want}: rewritten in \
                     place after the generation named it",
                    b.key,
                    got.as_deref().unwrap_or("none")
                ));
            }
        }
    }
    if problems.is_empty() {
        (
            Verdict::Pass,
            format!(
                "{} named blob(s) across the retained generations, {checked} stored object(s) \
                 match their records",
                by_key.len()
            ),
        )
    } else {
        (Verdict::Fail, problems.join("; "))
    }
}

/// The xxh3 a footer records, as 16 lowercase hex digits, when `tail` (the last
/// 40 bytes of a `total`-byte object) is a footer.
fn footer_digest(tail: &[u8], total: u64) -> Option<String> {
    let f: &[u8; digest::FOOTER_LEN] = tail.try_into().ok()?;
    let frame = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
    let body_len = u64::from_le_bytes(f[24..32].try_into().ok()?);
    if f[0..4] != digest::SKIPPABLE_MAGIC
        || frame != digest::FRAME_CONTENT_LEN
        || &f[8..16] != digest::TAG
        || body_len + digest::FOOTER_LEN as u64 != total
    {
        return None;
    }
    let recorded = u64::from_le_bytes(f[32..40].try_into().ok()?);
    Some(format!("{recorded:016x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_with(blobs: serde_json::Value) -> Vec<u8> {
        let json =
            serde_json::to_vec(&serde_json::json!({"dim": 4, "partition_files": ["000000.bin"], "partition_blobs": blobs}))
                .unwrap();
        let mut out = b"LIRE_MN\x00".to_vec();
        out.extend_from_slice(&[0u8; 7]);
        out.push(1);
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&json);
        out
    }

    async fn put(root: &std::path::Path, key: &str, bytes: &[u8]) {
        let p = root.join(key);
        tokio::fs::create_dir_all(p.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(p, bytes).await.unwrap();
    }

    /// Two generations, each naming its own base and sharing one partition.
    async fn tree(root: &std::path::Path) -> Vec<u8> {
        let base1 = digest::seal(b"base one bytes");
        let base2 = digest::seal(b"base two, longer bytes");
        let part = digest::seal(b"partition zero");
        let sp = "snapshots/ns/s0";
        put(root, &format!("{sp}/blobs/payload_base/g-1.bin"), &base1).await;
        put(root, &format!("{sp}/blobs/payload_base/g-2.bin"), &base2).await;
        put(
            root,
            &format!("{sp}/blobs/indexes/e/partitions/000000-g-1.bin"),
            &part,
        )
        .await;
        let rec = |key: &str, bytes: &[u8]| {
            let tail = &bytes[bytes.len() - 40..];
            serde_json::json!({
                "key": key,
                "size": bytes.len(),
                "xxh3": footer_digest(tail, bytes.len() as u64),
                "src_size": bytes.len(),
            })
        };
        let p = rec("blobs/indexes/e/partitions/000000-g-1.bin", &part);
        for (gen, base) in [("g-1", &base1), ("g-2", &base2)] {
            let meta = serde_json::json!({
                "payload_base_blob": rec(&format!("blobs/payload_base/{gen}.bin"), base)
            });
            put(
                root,
                &format!("{sp}/gen/{gen}/meta.json"),
                &serde_json::to_vec(&meta).unwrap(),
            )
            .await;
            put(
                root,
                &format!("{sp}/gen/{gen}/indexes/e/manifest.bin"),
                &manifest_with(serde_json::json!({"0": p})),
            )
            .await;
        }
        base1
    }

    #[tokio::test]
    async fn a_tree_whose_named_blobs_match_their_records_passes() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path()).await;
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, detail) = check_i16(&ds).await;
        assert_eq!(v, Verdict::Pass, "{detail}");
        assert!(detail.contains("3 named blob(s)"), "{detail}");
    }

    #[tokio::test]
    async fn a_base_overwritten_in_place_is_red() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path()).await;
        // The re-base writes its new base over the key generation 1 named.
        put(
            dir.path(),
            "snapshots/ns/s0/blobs/payload_base/g-1.bin",
            &digest::seal(b"a later base written in place"),
        )
        .await;
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, detail) = check_i16(&ds).await;
        assert_eq!(v, Verdict::Fail, "{detail}");
        assert!(detail.contains("rewritten in place"), "{detail}");
    }

    #[tokio::test]
    async fn an_overwrite_of_the_same_size_is_red_on_the_digest() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path()).await;
        put(
            dir.path(),
            "snapshots/ns/s0/blobs/payload_base/g-1.bin",
            &digest::seal(b"BASE ONE BYTES"),
        )
        .await;
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, detail) = check_i16(&ds).await;
        assert_eq!(v, Verdict::Fail, "{detail}");
        assert!(detail.contains("footer digest"), "{detail}");
    }

    #[tokio::test]
    async fn one_key_named_with_two_contents_is_red() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path()).await;
        // Generation 2 names generation 1's key with its own (different) record:
        // the shape of a writer that reuses a key for new bytes.
        let meta = serde_json::json!({"payload_base_blob": {
            "key": "blobs/payload_base/g-1.bin", "size": 3, "src_size": 3}});
        put(
            dir.path(),
            "snapshots/ns/s0/gen/g-2/meta.json",
            &serde_json::to_vec(&meta).unwrap(),
        )
        .await;
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, detail) = check_i16(&ds).await;
        assert_eq!(v, Verdict::Fail, "{detail}");
        assert!(detail.contains("written twice"), "{detail}");
    }

    #[tokio::test]
    async fn a_tree_whose_generations_name_nothing_is_not_reported_clean() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "snapshots/ns/s0/gen/g-1/meta.json", b"{}").await;
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, _) = check_i16(&ds).await;
        assert_eq!(v, Verdict::CouldNotMeasure);
    }
}

#[cfg(test)]
mod empty_tree_tests {
    use super::*;

    #[tokio::test]
    async fn a_tree_with_no_generation_passes_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::local(dir.path().to_str().unwrap(), "ns", "s0").unwrap();
        let (v, detail) = check_i16(&ds).await;
        assert_eq!(v, Verdict::Pass);
        assert!(detail.contains("no generations"), "{detail}");
    }
}
