# MVS benchmarks

This directory measures MVS against the open formats a team would otherwise pick for the same job. Everything runs
on one machine with Docker and Python. Nothing calls Mixpeek: the MVS writer and reader are the ones in this
repository (`index/`), and the object store is a local RustFS container.

Results: [`RESULTS.md`](RESULTS.md).

## The use case MVS is built for

A stateless reader answers **filtered top-k vector queries straight from object storage**, at a pinned version,
on a dataset that keeps taking small writes. No server holds the index in memory and no local disk cache is
assumed. The reader opens the prefix, fetches a few byte ranges and answers.

That is the path the spec's B.9 defines: one head, the code sections of the probed clusters, the f16 rerank rows of
the survivors, and the postings that turn a filter into a row set. Every object carries its own digest, writes are
create-only commits, and a compactor folds commits into generations.

## What is measured

Each query is run cold: a new reader, no cache, every byte fetched from the store.

| Measure | What it counts |
|---|---|
| recall@10 | overlap with exact brute-force top 10 under the same filter |
| round trips | sequential request waves before the answer: the latency floor on S3 |
| GETs | requests sent to the store |
| bytes read | response bytes from the store |
| latency | p50 and p95 wall time through the proxy, with its injected latency on and off |
| commit | latency, PUTs and bytes written to make 100 new rows visible to a new reader |
| freshness recall | recall@10 on queries whose answers include rows written after the last index build |
| storage | bytes at rest |
| build | wall time and peak memory to write the dataset and its indexes |

Formats are compared at matched recall. Each one sweeps its own search knobs, and the tables report the cheapest
setting that reaches recall@10 of 0.90 and of 0.95. A format with no vector index scans, which gives recall 1.0 at
the cost of reading every vector.

## Workloads

| Id | Workload |
|---|---|
| W1 | unfiltered top 10 |
| W2 | top 10 with an integer range filter keeping 99% and 1% of rows (VectorDBBench's `head_1p` and `tail_1p` sets) |
| W3 | top 10 with a keyword equality filter keeping 50%, 10%, 1% and 0.1% of rows |
| W4 | W1 and W3 with the top 10 hydrated: each hit returned with its payload fields |
| W5 | ten commits of 100 new rows, each followed by a W1 query that must see them |

## Data

VectorDBBench's Cohere sets: `cohere_small_100k` (100,000 x 768, cosine, the default on a laptop) and
`cohere_medium_1m` (1,000,000 x 768). `data.py` downloads them, adds the keyword column the W3 filters use
(derived from the row id, so every run gets the same values), and computes exact filtered ground truth.

## Formats

| Format | Version pinned | Index used |
|---|---|---|
| MVS | this repository | RaBitQ codes, f16 rerank, keyword and numeric postings |
| Lance | see `requirements.txt` | IVF_PQ and IVF_HNSW_SQ vector indexes, BTREE and BITMAP scalar indexes |
| Parquet | see `requirements.txt` | none: DuckDB scan with row-group statistics |
| Iceberg | see `requirements.txt` | none: PyIceberg scan with manifest and row-group pruning |
| Vortex | see `requirements.txt` | none: scan with its zone maps |
| Arrow IPC | see `requirements.txt` | none: scan |

## Run it

```bash
cd bench
docker compose up -d                 # RustFS on 127.0.0.1:9000
pip install -r requirements.txt
python data.py --set small           # about 320 MB, once
python run.py --set small            # writes results/<set>-<date>.json and prints the tables
```

`run.py --rtt-ms 20 --mbps 100` sets the proxy's injected latency and bandwidth per connection; the defaults
approximate S3 from a VM in the same region.
