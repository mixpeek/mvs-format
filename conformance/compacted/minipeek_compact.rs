//! A namespace minipeek wrote, compacted by the MVS shard's own compactor: the end-to-end proof that minipeek's
//! .mvs becomes Mixpeek-native data (a chain, a generation and its blobs) with nothing translated.
//!
//!   MINIPEEK_NS=<plane>/ns/<id>  COMPACT_OUT=<dir>  cargo test --test minipeek_compact -- --nocapture
//!
//! Loads every object of the namespace into a MemStore under its own key, runs the compactor until it has nothing
//! left to fold, checks the result with the shard's fsck and with msf-read (I19), and writes every object to
//! COMPACT_OUT as the fs tree readers take.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use bytes::Bytes;
use mvs_shard::v2::types::NamespaceId;
use mvs_shard::v2::write::commit_log::{CommitLog, CommitLogConfig, ObjectCommitLog};
use mvs_shard::v2::write::compactor::{Compactor, CompactorConfig};
use mvs_shard::v2::write::segment_sink::{SegmentSink, SinkConfig};
use mvs_shard::v2::write::store::{MemStore, SharedStore, WalStore};

#[tokio::test]
async fn compact_a_minipeek_namespace() {
    let Ok(src) = std::env::var("MINIPEEK_NS") else {
        eprintln!("MINIPEEK_NS not set: skipped");
        return;
    };
    let out = std::env::var("COMPACT_OUT").expect("COMPACT_OUT");
    let src = std::path::PathBuf::from(src);
    let id = src.file_name().unwrap().to_str().unwrap().to_string();
    let mem = Arc::new(MemStore::new());
    let mut loaded = 0;
    for e in walk(&src) {
        let rel = e.strip_prefix(&src).unwrap().to_str().unwrap().replace('\\', "/");
        let key = format!("ns/{id}/{rel}");
        WalStore::put(mem.as_ref(), &key, Bytes::from(std::fs::read(&e).unwrap())).await.unwrap();
        loaded += 1;
    }
    let s = Arc::new(SharedStore(mem.clone()));
    let log = ObjectCommitLog::new(s.clone(), CommitLogConfig::default());
    let n = NamespaceId::of(id.clone());
    let head = log.latest(&n).await.unwrap();
    let comp = Compactor::new(
        Arc::new(log.clone()),
        Arc::new(SegmentSink::new(s.clone(), SinkConfig { partition_rows: 64, split_rows: 160, ..SinkConfig::default() })),
        s.clone(),
        CompactorConfig { max_fold_bytes: 1 << 30, ..CompactorConfig::default() },
        None,
    );
    let mut folds = 0;
    while comp.run_once(&n).await.unwrap().is_some() {
        folds += 1;
    }
    let shard = mvs_shard::v2::segment::fsck::fsck(s.as_ref(), &n).await.unwrap();
    assert!(shard.clean(), "{:?}", shard.errors);
    assert!(shard.generations >= 1, "nothing was compacted");
    for k in mem.keys() {
        let b = WalStore::get(mem.as_ref(), &k).await.unwrap().unwrap();
        let p = std::path::Path::new(&out).join(&k);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, &b).unwrap();
    }
    let ds = msf_read::prefix::Dataset::local(&out, &id, "s0").unwrap();
    let r = msf_read::v2::check(&ds, &id).await.unwrap();
    assert_eq!(r.failed(), 0, "{r:?}");
    println!("namespace {id}: {loaded} objects loaded, WAL head {}, {folds} fold(s), {} generation(s), {} keys written, \
              msf-read: {} chain entries, {} failed", head.0, shard.generations, mem.keys().len(), r.chain_entries, r.failed());
}

fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(d).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else if !p.file_name().unwrap().to_str().unwrap().starts_with('.') {
            out.push(p);
        }
    }
    out.sort();
    out
}
