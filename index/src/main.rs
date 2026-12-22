//! `mvs-index`: build a generation from rows, and search it cold.
//!
//! ```text
//! mvs-index build  --uri <dir|s3://bucket/prefix> --ns <id> --vectors v.npy --payloads p.jsonl
//!                  [--field e] [--metric cosine|l2|ip] [--keyword label] [--numeric id]
//! mvs-index search --uri ... --ns <id> --queries q.npy [--k 10] [--budget BYTES] [--rerank N]
//!                  [--filter '{"op":"eq","field":"label","value":"p1"}'] [--hydrate]
//! ```
//!
//! `p.jsonl` holds one JSON object per row, in the order of `v.npy`'s rows, with the row's id under `"id"`.
//! `search` prints one JSON object per query: the hits and what the query read.

use std::io::{BufRead, Write};

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};

use mvs_index::{gen, search, store::Store, wal};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Build {
        #[arg(long)]
        uri: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        vectors: String,
        #[arg(long)]
        payloads: String,
        #[arg(long, default_value = "e")]
        field: String,
        #[arg(long, default_value = "cosine")]
        metric: String,
        #[arg(long)]
        keyword: Vec<String>,
        #[arg(long)]
        numeric: Vec<String>,
        #[arg(long, default_value_t = 2048)]
        partition_rows: usize,
        /// rabitq1 (1-bit sign codes), rabitq1pr (1-bit residual codes) or rq4 (4-bit residual codes); the last two
        /// need a dimension that is a multiple of 64.
        #[arg(long, default_value = "rabitq1")]
        codes: String,
        /// Cluster within each partition, as the MVS compactor does, instead of over every row.
        #[arg(long)]
        local: bool,
        #[arg(long, default_value_t = 20)]
        iters: usize,
        /// The writer id in the generation id; this process's id when absent.
        #[arg(long)]
        writer_uid: Option<u32>,
        /// A multi-vector field, `name=tokens.jsonl` (spec B.10): each line `{"id", "tokens": [[f32, ...], ...]}`.
        /// Repeat for more fields.
        #[arg(long)]
        multi: Vec<String>,
    },
    /// Step 1 of a build split across processes (the compactor's layout): which rows go to which partition.
    /// Writes JSON `{"dim", "rows", "partitions": [[row index, ...], ...]}`.
    Plan {
        #[arg(long)]
        vectors: String,
        #[arg(long, default_value = "cosine")]
        metric: String,
        #[arg(long, default_value_t = 2048)]
        partition_rows: usize,
        #[arg(long)]
        out: String,
    },
    /// Step 2, on any machine: encode some partitions' cluster objects into a stage directory. `vectors` holds
    /// those partitions' rows back to back and `ids` their ids in the same order (JSONL, each with `"id"`);
    /// `parts` is JSON `[{"pid", "start", "len"}]` naming each partition's rows in them.
    Encode {
        #[arg(long)]
        vectors: String,
        #[arg(long)]
        ids: String,
        #[arg(long)]
        parts: String,
        #[arg(long)]
        stage: String,
        #[arg(long, default_value = "cosine")]
        metric: String,
        #[arg(long, default_value = "rabitq1")]
        codes: String,
    },
    /// Step 3: make the generation current from every partition's staged object. `payloads` is every row's
    /// payload and id; the vectors are not read again.
    Finish {
        #[arg(long)]
        uri: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        payloads: String,
        #[arg(long)]
        stage: String,
        #[arg(long)]
        dim: usize,
        #[arg(long, default_value = "e")]
        field: String,
        #[arg(long, default_value = "cosine")]
        metric: String,
        #[arg(long)]
        keyword: Vec<String>,
        #[arg(long)]
        numeric: Vec<String>,
        #[arg(long, default_value = "rabitq1")]
        codes: String,
        #[arg(long)]
        writer_uid: Option<u32>,
    },
    /// Append rows as WAL commits of `batch` rows each, printing each commit's latency and writes.
    Append {
        #[arg(long)]
        uri: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        vectors: String,
        #[arg(long)]
        payloads: String,
        #[arg(long, default_value = "e")]
        field: String,
        #[arg(long, default_value_t = 100)]
        batch: usize,
    },
    /// Print the newest version of a namespace as JSON, for `search --at`.
    Version {
        #[arg(long)]
        uri: String,
        #[arg(long)]
        ns: String,
    },
    Search {
        #[arg(long)]
        uri: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        queries: String,
        #[arg(long, default_value = "e")]
        field: String,
        #[arg(long, default_value_t = 10)]
        k: usize,
        #[arg(long, default_value_t = 0)]
        budget: u64,
        #[arg(long, default_value_t = 512)]
        rerank: usize,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        hydrate: bool,
        #[arg(long, default_value_t = 65536)]
        gap: u64,
        /// Rerank rows at most this many rows apart share a GET: larger trades bytes for requests.
        #[arg(long, default_value_t = 32)]
        rerank_gap: u64,
        /// Resolve the newest version once, then read every query at it (no LIST, no chain entry per query).
        #[arg(long)]
        pin: bool,
        /// Read at this version (the JSON `version` prints), resolving nothing.
        #[arg(long)]
        at: Option<String>,
        /// Search only these query rows (comma separated); all when absent.
        #[arg(long)]
        only: Option<String>,
    },
}

/// A 2-d little-endian f32 `.npy`, C order.
fn read_npy(path: &str) -> Result<(usize, usize, Vec<f32>)> {
    let b = std::fs::read(path).with_context(|| format!("reading {path}"))?;
    ensure!(b.len() > 10 && &b[..6] == b"\x93NUMPY", "{path} is not a .npy file");
    let (hlen, start) = if b[6] == 1 {
        (u16::from_le_bytes([b[8], b[9]]) as usize, 10)
    } else {
        (u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize, 12)
    };
    let header = std::str::from_utf8(&b[start..start + hlen])?;
    ensure!(header.contains("'<f4'"), "{path}: only little-endian float32 is read");
    ensure!(header.contains("'fortran_order': False"), "{path}: only C order is read");
    let shape = header.split("'shape': (").nth(1).context("shape")?.split(')').next().context("shape")?;
    let dims: Vec<usize> = shape.split(',').filter(|s| !s.trim().is_empty()).map(|s| s.trim().parse()).collect::<Result<_, _>>()?;
    ensure!(dims.len() == 2, "{path}: a 2-d array is expected");
    let data = &b[start + hlen..];
    ensure!(data.len() == dims[0] * dims[1] * 4, "{path}: {} data bytes for shape {dims:?}", data.len());
    let v = data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    Ok((dims[0], dims[1], v))
}

/// Rows from a JSONL of payloads, each with its id under `"id"`, with no vectors.
fn read_payload_rows(payloads: &str) -> Result<Vec<gen::Row>> {
    let f = std::io::BufReader::new(std::fs::File::open(payloads).with_context(|| format!("reading {payloads}"))?);
    let mut rows = Vec::new();
    for (i, line) in f.lines().enumerate() {
        let mut payload: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&line?)?;
        let id = match payload.remove("id").with_context(|| format!("row {i} has no id"))? {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        };
        rows.push(gen::Row { id, vector: Vec::new(), payload });
    }
    Ok(rows)
}

/// `--multi name=tokens.jsonl`, each line `{"id": ..., "tokens": [[f32; dim]; n]}`: field to id to tokens.
fn read_multi(args: &[String]) -> Result<std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<Vec<f32>>>>> {
    let mut out = std::collections::BTreeMap::new();
    for a in args {
        let (name, path) = a.split_once('=').with_context(|| format!("--multi {a}: expected name=tokens.jsonl"))?;
        let f = std::io::BufReader::new(std::fs::File::open(path).with_context(|| format!("reading {path}"))?);
        let mut docs = std::collections::BTreeMap::new();
        for (i, line) in f.lines().enumerate() {
            #[derive(serde::Deserialize)]
            struct L {
                id: serde_json::Value,
                tokens: Vec<Vec<f32>>,
            }
            let l: L = serde_json::from_str(&line?).with_context(|| format!("{path} line {}", i + 1))?;
            let id = match l.id {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            };
            ensure!(docs.insert(id.clone(), l.tokens).is_none(), "{path}: {id} twice");
        }
        ensure!(out.insert(name.to_string(), docs).is_none(), "--multi {name} twice");
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
struct Part {
    pid: u32,
    start: usize,
    len: usize,
}

/// Rows from a `.npy` of vectors and a JSONL of payloads in the same order, each with its id under `"id"`.
fn read_rows(vectors: &str, payloads: &str) -> Result<Vec<gen::Row>> {
    let (n, dim, v) = read_npy(vectors)?;
    let f = std::io::BufReader::new(std::fs::File::open(payloads)?);
    let mut rows = Vec::with_capacity(n);
    for (i, line) in f.lines().enumerate() {
        let mut payload: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&line?)?;
        let id = match payload.remove("id").with_context(|| format!("row {i} has no id"))? {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        };
        ensure!(i < n, "{payloads} has more rows than {vectors}");
        rows.push(gen::Row { id, vector: v[i * dim..(i + 1) * dim].to_vec(), payload });
    }
    ensure!(rows.len() == n, "{payloads} has {} rows, {vectors} {n}", rows.len());
    Ok(rows)
}

fn metric(m: &str) -> Result<u32> {
    use mvs_index::rangeread::format::{METRIC_COSINE, METRIC_IP, METRIC_L2};
    Ok(match m {
        "cosine" => METRIC_COSINE,
        "l2" => METRIC_L2,
        "ip" => METRIC_IP,
        _ => bail!("metric {m}: cosine, l2 or ip"),
    })
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Append { uri, ns, vectors, payloads, field, batch } => {
            let rows = read_rows(&vectors, &payloads)?;
            let store = Store::open(&uri)?;
            for chunk in rows.chunks(batch.max(1)) {
                let ops: Vec<wal::Op> = chunk
                    .iter()
                    .map(|r| wal::Op::Upsert {
                        id: r.id.clone(),
                        vectors: vec![(field.clone(), r.vector.clone())],
                        payload: r.payload.clone(),
                    })
                    .collect();
                store.reset();
                let t = std::time::Instant::now();
                let n = wal::append(&store, &ns, &ops)?;
                println!(
                    "{}",
                    serde_json::json!({"commit": n, "rows": chunk.len(), "seconds": t.elapsed().as_secs_f64(),
                                       "writes": store.writes(), "reads": store.reads()})
                );
            }
        }
        Cmd::Plan { vectors, metric: m, partition_rows, out } => {
            let (n, dim, v) = read_npy(&vectors)?;
            let t = std::time::Instant::now();
            let opts = gen::BuildOpts { metric: metric(&m)?, partition_rows, global: false, ..Default::default() };
            let partitions = gen::plan(&v, dim, &opts);
            std::fs::write(&out, serde_json::to_vec(&serde_json::json!({"dim": dim, "rows": n, "partitions": partitions}))?)?;
            println!("{}", serde_json::json!({"rows": n, "dim": dim, "partitions": partitions.len(), "seconds": t.elapsed().as_secs_f64()}));
        }
        Cmd::Encode { vectors, ids, parts, stage, metric: m, codes } => {
            use rayon::prelude::*;
            let (n, dim, v) = read_npy(&vectors)?;
            let rows = read_payload_rows(&ids)?;
            ensure!(rows.len() == n, "{ids} has {} rows, {vectors} {n}", rows.len());
            let parts: Vec<Part> = serde_json::from_slice(&std::fs::read(&parts)?)?;
            let opts = gen::BuildOpts {
                metric: metric(&m)?,
                codes: mvs_index::rangeread::build::Codes::from_tag(Some(&codes))?,
                global: false,
                ..Default::default()
            };
            let t = std::time::Instant::now();
            let dir = std::path::Path::new(&stage);
            let bytes: Vec<u64> = parts
                .par_iter()
                .map(|p| {
                    ensure!(p.start + p.len <= n, "partition {} names rows past the {n} given", p.pid);
                    let ids = rows[p.start..p.start + p.len].iter().map(|r| r.id.clone()).collect();
                    let b = gen::encode_partition(p.pid, dim, ids, v[p.start * dim..(p.start + p.len) * dim].to_vec(), &opts)?;
                    gen::stage_write(dir, p.pid, &b)?;
                    Ok(b.bytes.len() as u64)
                })
                .collect::<Result<_>>()?;
            println!(
                "{}",
                serde_json::json!({"partitions": parts.len(), "rows": n, "bytes": bytes.iter().sum::<u64>(), "seconds": t.elapsed().as_secs_f64()})
            );
        }
        Cmd::Finish { uri, ns, payloads, stage, dim, field, metric: m, keyword, numeric, codes, writer_uid } => {
            let rows = read_payload_rows(&payloads)?;
            let store = Store::open(&uri)?;
            let t = std::time::Instant::now();
            let codes = mvs_index::rangeread::build::Codes::from_tag(Some(&codes))?;
            let opts = gen::BuildOpts { field, metric: metric(&m)?, keyword, numeric, codes, global: false, writer_uid, ..Default::default() };
            let built = gen::stage_read(std::path::Path::new(&stage))?;
            let read_s = t.elapsed().as_secs_f64();
            let done = gen::finish(&store, &ns, rows, dim, built, &opts)?;
            let mut out = serde_json::to_value(&done)?;
            out["seconds"] = serde_json::json!(t.elapsed().as_secs_f64());
            out["stage_read_seconds"] = serde_json::json!(read_s);
            out["writes"] = serde_json::to_value(store.writes())?;
            println!("{out}");
        }
        Cmd::Build { uri, ns, vectors, payloads, field, metric: m, keyword, numeric, partition_rows, codes, local, iters, writer_uid, multi } => {
            let rows = read_rows(&vectors, &payloads)?;
            let store = Store::open(&uri)?;
            let t = std::time::Instant::now();
            let codes = mvs_index::rangeread::build::Codes::from_tag(Some(&codes))?;
            let multi = read_multi(&multi)?;
            let opts = gen::BuildOpts { field, metric: metric(&m)?, partition_rows, keyword, numeric, codes, global: !local, iters, writer_uid, multi, ..Default::default() };
            let built = gen::build(&store, &ns, rows, &opts)?;
            let mut out = serde_json::to_value(&built)?;
            out["seconds"] = serde_json::json!(t.elapsed().as_secs_f64());
            out["writes"] = serde_json::to_value(store.writes())?;
            println!("{out}");
        }
        Cmd::Version { uri, ns } => {
            let store = Store::open(&uri)?;
            println!("{}", serde_json::to_string(&search::latest(&store, &ns)?)?);
        }
        Cmd::Search { uri, ns, queries, field, k, budget, rerank, filter, hydrate, gap, rerank_gap, pin, at, only } => {
            let (n, dim, q) = read_npy(&queries)?;
            let filter: Option<search::Filter> = filter.map(|f| serde_json::from_str(&f)).transpose()?;
            let rows: Vec<usize> = match only {
                Some(s) => s.split(',').map(|x| x.trim().parse()).collect::<Result<_, _>>()?,
                None => (0..n).collect(),
            };
            let p = search::Params { k, budget, rerank, hydrate, gap, rerank_gap };
            let store = Store::open(&uri)?;
            let version = match (at, pin) {
                (Some(v), _) => Some(serde_json::from_str::<search::Version>(&v)?),
                (None, true) => Some(search::latest(&store, &ns)?),
                (None, false) => None,
            };
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            for i in rows {
                ensure!(i < n, "query {i} of {n}");
                let t = std::time::Instant::now();
                let qv = &q[i * dim..(i + 1) * dim];
                let a = match &version {
                    Some(v) => search::search_at(&store, &ns, v, &field, qv, filter.as_ref(), &p)?,
                    None => search::search(&store, &ns, &field, qv, filter.as_ref(), &p)?,
                };
                let mut v = serde_json::to_value(&a)?;
                v["query"] = serde_json::json!(i);
                v["seconds"] = serde_json::json!(t.elapsed().as_secs_f64());
                writeln!(out, "{v}")?;
            }
        }
    }
    Ok(())
}
