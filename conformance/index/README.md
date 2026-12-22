# Generations written by `index/`

Namespaces written by `mvs-index` (this repository's `index/` crate), checked in so every reader is tested
against them on every push.

| Case | What it holds |
|---|---|
| `rq4-ns_rq4conf` | 600 rows of 64 dimensions, `codes=rq4` (spec B.4.6), keyword postings with code copies and numeric postings with a footer copy and a code column (B.7.9). `source/` holds the rows it was built from. |
| `multi-ns_mvconf` | 40 rows of 16 dimensions, 20 of them also holding a multi-vector field `colbert` (3 to 7 tokens of 32 dimensions, one token all zeros), so `meta.json` is format 3 with an `MVS_MVF1` object (spec B.10). |

Built with:

```bash
mvs-index build --uri conformance/index/rq4-ns_rq4conf --ns ns_rq4conf --vectors source/v.npy \
  --payloads source/p.jsonl --keyword label --numeric n --codes rq4 --partition-rows 200
```

```bash
mvs-index build --uri conformance/index/multi-ns_mvconf --ns ns_mvconf --vectors source/v.npy \
  --payloads source/p.jsonl --keyword label --partition-rows 20 --writer-uid 1 --multi colbert=source/colbert.jsonl
```

`python/tests/test_multivector.py` reads `multi-ns_mvconf`: every row's exact tokens, the tok8 section equal byte for
byte to the Python quantizer's, and MaxSim search over it.

`python/tests/test_index_corpus.py` reads the rq4 case with the pure-Python reader: every vector against the source at f16
precision, every payload, and every optional object through `mvs.accel.verify`.
