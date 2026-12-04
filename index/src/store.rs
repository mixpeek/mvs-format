//! Object storage for the builder and the searcher: a local directory or an S3 bucket, through OpenDAL.
//!
//! Every read is counted. A search issues its reads in waves ([`Store::get_ranges`]); the requests of one wave
//! run concurrently and the next wave waits for the last of them, so `waves` is the number of sequential round
//! trips the query cost, the latency floor on a remote store.

use std::sync::Mutex;

use anyhow::{Context, Result};
use opendal::Operator;

/// What a sequence of calls read from the store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Reads {
    /// Sequential request waves: LISTs and GETs that had to wait for an earlier answer.
    pub waves: u64,
    pub gets: u64,
    pub lists: u64,
    pub bytes: u64,
}

/// What a sequence of calls wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Writes {
    pub puts: u64,
    pub bytes: u64,
}

pub struct Store {
    op: Operator,
    root: String,
    rt: tokio::runtime::Runtime,
    reads: Mutex<Reads>,
    writes: Mutex<Writes>,
}

/// One ranged GET: `(key, offset, length)`; a length of `u64::MAX` reads to the end.
pub type Range = (String, u64, u64);

impl Store {
    /// `s3://bucket/prefix` (endpoint from `AWS_ENDPOINT_URL`, region from `AWS_REGION`), or a local directory.
    pub fn open(uri: &str) -> Result<Self> {
        let (op, root) = if let Some(rest) = uri.strip_prefix("s3://") {
            let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
            let mut b = opendal::services::S3::default()
                .bucket(bucket)
                .region(&std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".into()));
            if let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL") {
                b = b.endpoint(&endpoint);
            }
            (Operator::new(b).context("opening the S3 store")?, prefix.trim_matches('/').to_string())
        } else {
            let dir = uri.strip_prefix("file://").unwrap_or(uri);
            std::fs::create_dir_all(dir).with_context(|| format!("creating {dir}"))?;
            let b = opendal::services::Fs::default().root(dir);
            (Operator::new(b).context("opening the local store")?, String::new())
        };
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?;
        Ok(Store { op, root, rt, reads: Mutex::default(), writes: Mutex::default() })
    }

    fn key(&self, k: &str) -> String {
        if self.root.is_empty() {
            k.to_string()
        } else {
            format!("{}/{k}", self.root)
        }
    }

    pub fn reads(&self) -> Reads {
        *self.reads.lock().unwrap()
    }

    pub fn writes(&self) -> Writes {
        *self.writes.lock().unwrap()
    }

    pub fn reset(&self) {
        *self.reads.lock().unwrap() = Reads::default();
        *self.writes.lock().unwrap() = Writes::default();
    }

    pub fn put(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let n = bytes.len() as u64;
        self.rt
            .block_on(self.op.write(&self.key(key), bytes))
            .with_context(|| format!("PUT {key}"))?;
        let mut w = self.writes.lock().unwrap();
        w.puts += 1;
        w.bytes += n;
        Ok(())
    }

    /// A create-only PUT: refused when the key exists. On S3 the store decides (`If-None-Match: *`); a local
    /// directory has no such condition, so it is checked first, which is safe for one writer per namespace.
    pub fn put_if_absent(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let path = self.key(key);
        let n = bytes.len() as u64;
        self.rt.block_on(async {
            let r = self.op.write_with(&path, bytes.clone()).if_not_exists(true).await;
            match r {
                Ok(_) => Ok(()),
                Err(e) if e.kind() == opendal::ErrorKind::ConditionNotMatch => {
                    anyhow::bail!("{key} exists: a commit with this number was written first")
                }
                Err(e) if e.kind() == opendal::ErrorKind::Unsupported => {
                    anyhow::ensure!(!self.op.exists(&path).await?, "{key} exists: a commit with this number was written first");
                    self.op.write(&path, bytes).await.map(|_| ()).map_err(Into::into)
                }
                Err(e) => Err(anyhow::Error::from(e).context(format!("PUT {key}"))),
            }
        })?;
        let mut w = self.writes.lock().unwrap();
        w.puts += 1;
        w.bytes += n;
        Ok(())
    }

    /// Many PUTs, `concurrency` in flight.
    pub fn put_many(&self, objects: Vec<(String, Vec<u8>)>, concurrency: usize) -> Result<()> {
        use futures::StreamExt;
        let n = objects.len() as u64;
        let bytes: u64 = objects.iter().map(|(_, b)| b.len() as u64).sum();
        self.rt.block_on(async {
            let mut s = futures::stream::iter(objects.into_iter().map(|(k, b)| {
                let path = self.key(&k);
                async move { self.op.write(&path, b).await.with_context(|| format!("PUT {k}")) }
            }))
            .buffer_unordered(concurrency.max(1));
            while let Some(r) = s.next().await {
                r?;
            }
            Ok::<_, anyhow::Error>(())
        })?;
        let mut w = self.writes.lock().unwrap();
        w.puts += n;
        w.bytes += bytes;
        Ok(())
    }

    /// One wave of ranged GETs, concurrently; the answers in request order.
    pub fn get_ranges(&self, reqs: &[Range]) -> Result<Vec<Vec<u8>>> {
        if reqs.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.rt.block_on(futures::future::try_join_all(reqs.iter().map(|(k, off, len)| {
            let path = self.key(k);
            async move {
                let r = if *len == u64::MAX {
                    if *off == 0 {
                        self.op.read(&path).await
                    } else {
                        self.op.read_with(&path).range(*off..).await
                    }
                } else {
                    self.op.read_with(&path).range(*off..*off + *len).await
                };
                r.map(|b| b.to_vec()).with_context(|| format!("GET {k} [{off}, +{len})"))
            }
        })))?;
        let mut r = self.reads.lock().unwrap();
        r.waves += 1;
        r.gets += reqs.len() as u64;
        r.bytes += out.iter().map(|b| b.len() as u64).sum::<u64>();
        Ok(out)
    }

    /// [`Store::get_ranges`] with ranges of one key at most `gap` bytes apart (and at most `max` long merged)
    /// read as one GET. The bytes of each range, in request order.
    pub fn get_merged(&self, reqs: &[Range], gap: u64, max: u64) -> Result<Vec<Vec<u8>>> {
        let mut idx: Vec<usize> = (0..reqs.len()).collect();
        idx.sort_by(|&a, &b| (&reqs[a].0, reqs[a].1).cmp(&(&reqs[b].0, reqs[b].1)));
        let mut groups: Vec<(String, u64, u64, Vec<usize>)> = Vec::new();
        for i in idx {
            let (k, off, len) = &reqs[i];
            anyhow::ensure!(*len != u64::MAX, "a merged read needs lengths");
            match groups.last_mut() {
                Some((gk, s, e, m)) if gk == k && *off <= *e + gap && off + len - *s <= max => {
                    *e = (*e).max(off + len);
                    m.push(i);
                }
                _ => groups.push((k.clone(), *off, off + len, vec![i])),
            }
        }
        let merged: Vec<Range> = groups.iter().map(|(k, s, e, _)| (k.clone(), *s, e - s)).collect();
        let got = self.get_ranges(&merged)?;
        let mut out = vec![Vec::new(); reqs.len()];
        for ((_, s, _, m), b) in groups.iter().zip(&got) {
            for &i in m {
                let at = (reqs[i].1 - s) as usize;
                out[i] = b.get(at..at + reqs[i].2 as usize).context("short merged range")?.to_vec();
            }
        }
        Ok(out)
    }

    /// [`Store::get_ranges`] where a missing object is `None` rather than an error, for objects a version may
    /// or may not have.
    pub fn get_ranges_opt(&self, reqs: &[Range]) -> Result<Vec<Option<Vec<u8>>>> {
        if reqs.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.rt.block_on(futures::future::try_join_all(reqs.iter().map(|(k, off, len)| {
            let path = self.key(k);
            async move {
                let r = if *len == u64::MAX {
                    self.op.read(&path).await
                } else {
                    self.op.read_with(&path).range(*off..*off + *len).await
                };
                match r {
                    Ok(b) => Ok(Some(b.to_vec())),
                    Err(e) if e.kind() == opendal::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(anyhow::Error::from(e).context(format!("GET {k}"))),
                }
            }
        })))?;
        let mut r = self.reads.lock().unwrap();
        r.waves += 1;
        r.gets += reqs.len() as u64;
        r.bytes += out.iter().flatten().map(|b| b.len() as u64).sum::<u64>();
        Ok(out)
    }

    pub fn get(&self, key: &str) -> Result<Vec<u8>> {
        Ok(self.get_ranges(&[(key.to_string(), 0, u64::MAX)])?.pop().unwrap())
    }

    /// Keys under `prefix`, sorted, relative to the store root. One wave.
    pub fn list(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self.list_many(&[prefix.to_string()])?.pop().unwrap())
    }

    /// Several LISTs in one wave: the keys under each prefix, sorted, relative to the store root.
    pub fn list_many(&self, prefixes: &[String]) -> Result<Vec<Vec<String>>> {
        let strip = if self.root.is_empty() { 0 } else { self.root.len() + 1 };
        let out = self.rt.block_on(futures::future::try_join_all(prefixes.iter().map(|prefix| {
            let full = self.key(prefix);
            async move {
                let entries = self.op.list_with(&full).recursive(true).await.with_context(|| format!("LIST {prefix}"))?;
                let mut keys: Vec<String> = entries
                    .into_iter()
                    .filter(|e: &opendal::Entry| !e.path().ends_with('/'))
                    .map(|e: opendal::Entry| e.path()[strip..].to_string())
                    .collect();
                keys.sort();
                Ok::<_, anyhow::Error>(keys)
            }
        })))?;
        let mut r = self.reads.lock().unwrap();
        r.waves += 1;
        r.lists += prefixes.len() as u64;
        Ok(out)
    }
}
