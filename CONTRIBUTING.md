# Contributing to mvs-format

Thanks for helping. This repository holds the MVS format's spec, two independent readers (`reader/` in Rust,
`python/` in pure Python), the conformance corpus every reader must pass, and the checks that compare live
namespaces with the APIs that serve them.

## Sign your commits (DCO)

Every commit carries a `Signed-off-by:` line, which certifies the [Developer Certificate of
Origin](https://developercertificate.org/). `git commit -s` adds it. CI refuses a pull request with an unsigned
commit. There is no CLA.

## Run the checks

```bash
pip install -e 'python[dev]'
pytest -q python/tests                                  # the corpus, the SQL mapping, every connector
python conformance/build.py && git diff --exit-code -- conformance   # the corpus is what build.py makes
cargo test --locked --manifest-path reader/Cargo.toml   # the Rust reader
```

The `engines` CI job runs the Spark, Ray, PyTorch, Daft and Hugging Face tests, which need heavier installs. The
`lifecycle` job reads a live minipeek namespace through DuckDB, Polars, pandas, Parquet and Looker's driver and
compares it with minipeek's API. See [`lifecycle/`](lifecycle/).

## Changing the format

The spec is the contract, so a format change goes through more steps than a code change:

1. Open an issue with the **Spec change** form: what changes, why, and what an older reader does with the new
   bytes.
2. The change lands with both readers updated. A feature that only one implementation reads is not part of the
   format. Parquet holds itself to the same rule.
3. It adds conformance cases: at least one valid namespace that uses it, and an invalid one a reader must refuse
   if the change brings a new way to be wrong. `conformance/invalid/` is this repository's set of broken
   reproducers, like parquet-testing's `bad_data/`.
4. It follows the evolution rules in [`spec/format-v2.md`](spec/format-v2.md) Part C. A reader refuses a version
   or tag it does not know (A.6), so nothing is ever read as something else.

## Adding a connector

A connector is a function in `python/mvs_format/connectors.py` (or its own module, such as `looker.py` or `langchain.py`).
Its engine is an optional extra in `python/pyproject.toml`, so `pip install mvs-format` stays small. Add a test that
runs a real query through the engine, add a row to [`docs/integrations.md`](docs/integrations.md), and make sure a
CI job installs the engine so the test cannot skip.

## Releases

A maintainer publishes a GitHub release whose tag `vX.Y.Z` matches the version in `python/pyproject.toml` and
`mvs.__version__`. [`publish.yml`](.github/workflows/publish.yml) runs the tests and sends the package to PyPI by
trusted publishing (no stored token). [`release-assets.yml`](.github/workflows/release-assets.yml) checks the tag
against both versions and attaches the conformance corpus, the spec, the package and SHA256SUMS to the release.
Record user-visible changes in [`CHANGELOG.md`](CHANGELOG.md) under Unreleased as they land.
