//! Reading a `.mvs` prefix from any object store opendal supports.
//!
//! A `.mvs` dataset is a PREFIX, never a file (MSF-SPEC § 1): many small objects
//! under a documented tree, because every serving property MVS sells depends on
//! that shape. This module is the only place that talks to storage, so the
//! parsers stay pure and testable on bytes.

use anyhow::{bail, Context, Result};
use opendal::Operator;

/// Where a dataset lives: a store, and the `snapshots/<ns>/<shard>` path inside
/// it.
pub struct Dataset {
    op: Operator,
    root: String,
    pub namespace_id: String,
    pub shard_id: String,
}

/// Everything under a shard prefix that a reader addresses by name.
impl Dataset {
    /// Open a dataset on the local filesystem. `root` is the directory that
    /// CONTAINS `snapshots/`, matching the store prefix layout
    /// (`<root>/mvs/snapshots/...` when the store prefix is the usual `mvs`).
    pub fn local(root: &str, namespace_id: &str, shard_id: &str) -> Result<Self> {
        let b = opendal::services::Fs::default().root(root);
        let op = Operator::new(b).context("opening the local store")?;
        Ok(Dataset {
            op,
            root: String::new(),
            namespace_id: namespace_id.to_string(),
            shard_id: shard_id.to_string(),
        })
    }

    /// Open a dataset in a GCS bucket. `store_prefix` is the tree root inside
    /// the bucket, which every deployed plane writes as `mvs`.
    pub fn gcs(
        bucket: &str,
        store_prefix: &str,
        namespace_id: &str,
        shard_id: &str,
    ) -> Result<Self> {
        let b = opendal::services::Gcs::default().bucket(bucket);
        let op = Operator::new(b).context("opening the GCS store")?;
        Ok(Dataset {
            op,
            root: store_prefix.trim_end_matches('/').to_string(),
            namespace_id: namespace_id.to_string(),
            shard_id: shard_id.to_string(),
        })
    }

    /// Open a dataset in an S3 bucket, or any S3-compatible store. Credentials come
    /// from the usual AWS environment; `AWS_ENDPOINT_URL` names a store other than
    /// AWS (RustFS, SeaweedFS, MinIO), and `AWS_REGION` defaults to us-east-1.
    pub fn s3(
        bucket: &str,
        store_prefix: &str,
        namespace_id: &str,
        shard_id: &str,
    ) -> Result<Self> {
        let mut b = opendal::services::S3::default()
            .bucket(bucket)
            .region(&std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".into()));
        if let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL") {
            b = b.endpoint(&endpoint);
        }
        let op = Operator::new(b).context("opening the S3 store")?;
        Ok(Dataset {
            op,
            root: store_prefix.trim_end_matches('/').to_string(),
            namespace_id: namespace_id.to_string(),
            shard_id: shard_id.to_string(),
        })
    }

    /// A key relative to the store's tree root (the v2 layout's `ns/...`).
    pub fn store_key(&self, rest: &str) -> String {
        self.key(rest)
    }

    fn key(&self, rest: &str) -> String {
        if self.root.is_empty() {
            rest.to_string()
        } else {
            format!("{}/{}", self.root, rest)
        }
    }

    /// The shard's root, above `latest/`. Generations and the commit chain live
    /// here, so a PITR-aware check needs it rather than the snapshot prefix.
    pub fn shard_prefix(&self) -> String {
        self.key(&format!(
            "snapshots/{}/{}",
            self.namespace_id, self.shard_id
        ))
    }

    /// Where generation directories live.
    pub fn generation_prefix(&self) -> String {
        format!("{}/gen", self.shard_prefix())
    }

    /// Where the sequenced commit chain's sequenced commit-chain entries live.
    pub fn commit_chain_prefix(&self) -> String {
        format!("{}/commits", self.shard_prefix())
    }

    /// The BLOB root. Partitions, payloads and `shard.bin` live here whichever
    /// generation is live: the gen/ metadata move moved the METADATA under `gen/<id>/` and
    /// left the blobs shared, which is what makes a generation cheap.
    pub fn snapshot_prefix(&self) -> String {
        self.key(&format!(
            "snapshots/{}/{}/latest",
            self.namespace_id, self.shard_id
        ))
    }

    /// The METADATA root: `meta.json` and the per-index manifests.
    ///
    /// Equal to [`Self::snapshot_prefix`] before the gen/ metadata move's cutover, and that is
    /// why reading `latest/` unconditionally looked correct for as long as it
    /// did. After it, a validator reading `latest/` reports a live dataset's
    /// meta.json as absent.
    pub fn metadata_root(&self, gen_id: Option<&str>) -> String {
        match gen_id {
            None => self.snapshot_prefix(),
            Some(g) => self.key(&format!(
                "snapshots/{}/{}/gen/{}",
                self.namespace_id, self.shard_id, g
            )),
        }
    }

    pub fn wal_prefix(&self) -> String {
        self.key(&format!("wal/{}/{}", self.namespace_id, self.shard_id))
    }

    /// the WAL stream owner document, which is where a reader
    /// OBSERVES the live `history_id`.
    pub fn wal_owner_key(&self) -> String {
        self.key(&format!(
            "wal/{}/{}/owner.json",
            self.namespace_id, self.shard_id
        ))
    }

    /// lineage records (MSF-SPEC 3.7). A sibling of `snapshots/`,
    /// `wal/` and `leader/` rather than a child of any of them: a record
    /// outlives the generations and WAL of its own history.
    pub fn lineage_prefix(&self) -> String {
        self.key(&format!("lineages/{}/{}", self.namespace_id, self.shard_id))
    }

    pub fn lineage_record_key(&self, history_id: &str) -> String {
        self.key(&format!(
            "lineages/{}/{}/{}.json",
            self.namespace_id, self.shard_id, history_id
        ))
    }

    /// the serving chain (MSF-SPEC 3.9). A sibling of `snapshots/`,
    /// `wal/` and `lineages/` for the reason a lineage record is one: the chain
    /// NAMES which prefix serves, so it cannot live inside the thing it names.
    pub fn serving_chain_prefix(&self) -> String {
        self.key(&format!("serving/{}/{}", self.namespace_id, self.shard_id))
    }

    /// One serving-chain entry, by its `{epoch:020}-{seq:010}` basename.
    pub fn serving_entry_key(&self, entry_name: &str) -> String {
        format!("{}/{}", self.serving_chain_prefix(), entry_name)
    }

    /// A prefix NAMED BY a serving entry, resolved against this store's root.
    ///
    /// Only prepends the root: entry prefixes are opaque to resolution (3.9),
    /// so anything more would be this reader inventing a convention the writer
    /// never promised.
    pub fn served_prefix(&self, prefix: &str) -> String {
        self.key(prefix.trim_end_matches('/'))
    }

    /// MSF-SPEC 3.8 — where a content-addressed artifact lives.
    ///
    /// `sha256(object) == key == reference`, one rule for fsck, the sweep and
    /// the applier alike, because the bytes ARE the artifact with no envelope.
    /// Scoped per `N/S` like snapshots, wal and lineages: content addressing
    /// would permit bucket-global dedupe and 3.8 forgoes it deliberately, since
    /// a shared artifact would need cross-dataset reference counting before any
    /// GC decision.
    pub fn artifact_key(&self, hex: &str) -> String {
        self.key(&format!(
            "artifacts/{}/{}/sha256/{}",
            self.namespace_id, self.shard_id, hex
        ))
    }

    pub fn leader_key(&self) -> String {
        self.key(&format!(
            "leader/{}/{}/leader.json",
            self.namespace_id, self.shard_id
        ))
    }

    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        Ok(self
            .op
            .read(key)
            .await
            .with_context(|| format!("reading {key}"))?
            .to_vec())
    }

    /// `Ok(None)` for a genuinely absent object; `Err` for a present object that
    /// could not be read. Callers act differently on the two, and collapsing
    /// them is how an unreadable object becomes an "empty dataset".
    pub async fn get_if_present(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match self.op.read(key).await {
            Ok(b) => Ok(Some(b.to_vec())),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(None),
            Err(e) => bail!("reading {key}: {e}"),
        }
    }

    /// Plan 4.32: the size of `key`, or `None` when it is absent.
    pub async fn size_if_present(&self, key: &str) -> Result<Option<u64>> {
        match self.op.stat(key).await {
            Ok(m) => Ok(Some(m.content_length())),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(None),
            Err(e) => bail!("stat {key}: {e}"),
        }
    }

    /// Plan 4.32: the last `len` bytes of an object of `size` bytes.
    pub async fn tail(&self, key: &str, size: u64, len: u64) -> Result<Vec<u8>> {
        let start = size.saturating_sub(len);
        Ok(self
            .op
            .read_with(key)
            .range(start..size)
            .await
            .with_context(|| format!("reading the tail of {key}"))?
            .to_vec())
    }

    /// Immediate children of a prefix, as basenames.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let p = if prefix.ends_with('/') {
            prefix.to_string()
        } else {
            format!("{prefix}/")
        };
        let entries = self
            .op
            .list(&p)
            .await
            .with_context(|| format!("listing {p}"))?;
        // EXCLUDE THE PREFIX ITSELF. opendal's fs lister returns the directory
        // being listed as its own entry, whose `name()` is the last path
        // segment — so listing `.../indexes/` yields an entry called `indexes`
        // beside the real children. Passed through, it becomes a phantom index
        // named `indexes` with no manifest, and fsck reports a healthy tree as
        // unverifiable. Filtering on the PATH rather than the name is what makes
        // this correct for a child that legitimately shares the prefix's name.
        Ok(entries
            .into_iter()
            .filter(|e| e.path() != p)
            .map(|e| e.name().trim_end_matches('/').to_string())
            .filter(|n| !n.is_empty() && n != ".")
            .collect())
    }
}
