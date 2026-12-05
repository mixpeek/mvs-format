# Generations written by `index/`

Namespaces written by `mvs-index` (this repository's `index/` crate), checked in so every reader is tested
against them on every push.

| Case | What it holds |
|---|---|
| `rq4-ns_rq4conf` | 600 rows of 64 dimensions, `codes=rq4` (spec B.4.6), keyword postings with code copies and numeric postings with a footer copy and a code column (B.7.9). `source/` holds the rows it was built from. |

Built with:

```bash
mvs-index build --uri conformance/index/rq4-ns_rq4conf --ns ns_rq4conf --vectors source/v.npy \
  --payloads source/p.jsonl --keyword label --numeric n --codes rq4 --partition-rows 200
```

`python/tests/test_index_corpus.py` reads it with the pure-Python reader: every vector against the source at f16
precision, every payload, and every optional object through `mvs.accel.verify`.
