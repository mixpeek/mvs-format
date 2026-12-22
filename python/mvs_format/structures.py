"""Every vector structure the format holds, machine-readable, each with a fixture a consumer can round-trip and query.

    from mvs_format import STRUCTURES, TECHNIQUE_TAGS
    for s in STRUCTURES:
        w = mvs_format.open(root).writer(f"ns_{s['name']}")
        for doc_id, vector in s["fixture"]["docs"].items():
            w.upsert(doc_id, {}, {"v": vector})
        w.commit()
        search = getattr(mvs_format, s["search"])
        hits = search(root, "v", s["fixture"]["query"], k=10, namespace=f"ns_{s['name']}")
        assert [h[0] for h in hits] == s["fixture"]["expected"], s["name"]

A consumer's CI that runs this loop fails by name when a release adds a structure it cannot handle. STRUCTURES lists
vector kinds (the WAL's Dense, Sparse and Multi, spec A.3.3.2); TECHNIQUE_TAGS is the registry of section 6.1, the
index techniques a field may carry, which change how a generation stores and searches a field and never the answer
set a structure's fixture checks.
"""

from __future__ import annotations

STRUCTURES: list[dict] = [
    {
        "name": "dense",
        "wal_kind": "Dense",
        "shape": "one float32 vector per document",
        "scorer": "cosine (default), dot or l2 (spec section 2 metric codes)",
        "search": "search",
        "generation_object": "cluster objects MVS_RRC2 under blobs/rr/<field>/ (part 2), with a head per field",
        "fixture": {
            "docs": {"a": [1.0, 0.0, 0.0], "b": [0.6, 0.8, 0.0], "c": [0.0, 0.0, 1.0]},
            "query": [1.0, 0.1, 0.0],
            "expected": ["a", "b", "c"],
        },
    },
    {
        "name": "sparse",
        "wal_kind": "Sparse",
        "shape": "u32 indices with float32 values per document",
        "scorer": "dot product over shared indices",
        "search": "search_sparse",
        "generation_object": None,  # v2 generations refuse sparse fields: they stay in the WAL (A.3.3.2, B.11)
        "fixture": {
            "docs": {
                "a": {"indices": [1, 5], "values": [1.0, 0.5]},
                "b": {"indices": [5, 9], "values": [2.0, 1.0]},
                "c": {"indices": [2], "values": [3.0]},
            },
            "query": {"indices": [5, 9], "values": [1.0, 1.0]},
            "expected": ["b", "a", "c"],
        },
    },
    {
        "name": "multi",
        "wal_kind": "Multi",
        "shape": "a (tokens, dim) float32 matrix per document; token counts may differ",
        "scorer": "MaxSim: per query token the best cosine over the document's tokens, summed (multivec.maxsim)",
        "search": "search_multi",
        "generation_object": "MVS_MVF1 under blobs/mv/<field>/<gen_id>.mvf (B.10), meta.json format 3 or 4",
        "fixture": {
            "docs": {
                "a": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                "b": [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]],
                "c": [[0.0, 0.0, 1.0]],
            },
            "query": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "expected": ["a", "b", "c"],
        },
    },
]

# Section 6.1's registry: key -> (accepted values, None for any decimal u64; the vector kind it applies to;
# whether it shapes the stored bytes).
TECHNIQUE_TAGS: dict[str, dict] = {
    "layout": {"values": ["range_read"], "applies_to": "any", "shaping": False},
    "layout_version": {"values": ["1"], "applies_to": "any", "shaping": False},
    "codes": {"values": ["rabitq1", "rabitq1pr", "rq4"], "applies_to": "dense", "shaping": True},
    "rerank": {"values": ["f16"], "applies_to": "dense", "shaping": True},
    "centroids": {"values": ["q4", "i8"], "applies_to": "any", "shaping": True},
    "head": {"values": ["one_level", "two_level"], "applies_to": "dense", "shaping": False},
    "attr": {"values": ["sq4"], "applies_to": "dense", "shaping": True},
    "candidates": {"values": ["plaid", "muvera"], "applies_to": "multi", "shaping": True},
    "tokens": {"values": ["int8"], "applies_to": "multi", "shaping": True},
    "token_pooling": {"values": ["off", "2", "3"], "applies_to": "multi", "shaping": True},
    "modality": {"values": ["text", "visual"], "applies_to": "multi", "shaping": False},
    "cluster_size": {"values": None, "applies_to": "any", "shaping": True},
    "candidates_version": {"values": None, "applies_to": "multi", "shaping": True},
    "plaid_centroids": {"values": None, "applies_to": "multi", "shaping": True},
    "plaid_coarse": {"values": None, "applies_to": "multi", "shaping": True},
    "max_doc_tokens": {"values": None, "applies_to": "multi", "shaping": False},
}
