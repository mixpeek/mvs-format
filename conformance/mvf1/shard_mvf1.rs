//! Writes conformance/mvf1/ with the MVS shard's own MVS_MVF1 encoder and MaxSim scorer.
//!
//! gen.sh builds this file against source taken unchanged from the shard (server/mvs/shard-rs at the commit gen.sh
//! names): `v2/segment/multi.rs` whole, and from `index/multivec.rs` and `index/simd.rs` the functions it calls
//! (`encode_rows`, `row8_bytes`, `row1_bytes`, `row32_bytes`, `MultiVec`, `maxsim_f32`, `maxsim_rows8`,
//! `dot_product_generic`, `l2_norm`, `cosine_with_norm`). The one stand-in is `dot_product`, which here always calls
//! `dot_product_generic`; the shard calls the same function, compiled with AVX2 on x86_64 (the shard's own comments
//! say the results are bit-identical: no fused multiply-add, lanes summed in the same order).
//!
//! Output (argv[1] is the directory):
//! - `field.mvf`: one field's object, as `put_multi` writes it.
//! - `multi.json`: the `MultiRef` `meta.json` records for it under `multi.<field>`.
//! - `docs.json`: the documents' ids and tokens (f32, printed so they parse back to the same f32).
//! - `scores.json`: per query, every document of the query's dimension with the shard's score from its tok8 rows
//!   (`maxsim_rows8`, what a generation row scores) and from its exact f32 tokens (`maxsim_f32`, what a tail row
//!   scores), each as an f32 and its bit pattern.

mod index {
    pub mod multivec;
    pub mod simd;
}
#[allow(dead_code)]
mod multi;

use index::multivec::{maxsim_f32, maxsim_rows8, MultiVec};
use serde_json::{json, Value};
use xxhash_rust::xxh3::xxh3_64;

const NS: &str = "ns_mvf1conf";
const FIELD: &str = "colbert";
const GEN: &str = "g-18446744073709551612-6d766631";

/// The shard's own test helper (`multi.rs` tests `toks`).
fn toks(n: usize, dim: usize, seed: f32) -> Vec<Vec<f32>> {
    (0..n)
        .map(|i| (0..dim).map(|j| ((i * dim + j) as f32 * 0.37 + seed).sin()).collect())
        .collect()
}

fn f32s(v: &[f32]) -> Value {
    Value::Array(v.iter().map(|x| json!(x)).collect())
}

fn main() -> anyhow::Result<()> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("an output directory"));
    // Rounding edges for the int8 rows: a zero token (amax 0, every value 0), halves that round away from zero
    // (x / amax * 127 exactly k + 0.5), and negative values.
    let edges = vec![
        vec![0.0f32; 8],
        vec![127.0, 0.5, -0.5, 1.5, -1.5, 2.5, -2.5, 63.5],
        vec![-2.0, 1.0, -1.0, 0.25, -0.75, 2.0, 0.0, -0.0],
    ];
    // Sorted by id bytes, as `encode` requires. Dimensions 8 (whole lanes), 6 (remainder only) and 12 (both).
    let docs: Vec<(&str, Vec<Vec<f32>>)> = vec![
        ("a", toks(3, 8, 0.1)),
        ("b", toks(5, 8, 0.7)),
        ("c/\u{e9}", toks(2, 8, 1.3)),
        ("d-edges", edges),
        ("e", toks(4, 6, 2.0)),
        ("f", toks(3, 12, 2.6)),
        ("g", toks(1, 8, 3.3)),
    ];
    let rows: Vec<multi::DocRows> = docs
        .iter()
        .map(|(id, t)| multi::DocRows::encode(id, t))
        .collect::<anyhow::Result<_>>()?;
    let (bytes, s) = multi::encode(&rows)?;
    // Decode it back with the shard's own decoder before writing anything.
    assert_eq!(multi::decode(&bytes, &s)?, rows);

    let key = format!("ns/{NS}/blobs/mv/{FIELD}/{GEN}.mvf");
    let block = |(off, len, xxh3): (u64, u64, u64)| json!({"key": key, "off": off, "len": len, "xxh3": xxh3});
    let multi_ref = json!({
        "obj": {"key": key, "size": bytes.len(), "xxh3": xxh3_64(&bytes)},
        "docs": s.docs, "tokens": s.tokens, "floats": s.floats,
        "dir": block(s.dir), "tok8": block(s.tok8), "tok32": block(s.tok32),
    });

    let queries: Vec<(&str, Vec<Vec<f32>>)> = vec![
        ("q8", toks(3, 8, 2.2)),
        ("q8-doc-a", toks(3, 8, 0.1)),
        ("q6", toks(2, 6, 0.4)),
        ("q12", toks(2, 12, 1.1)),
    ];
    let mut scores = Vec::new();
    for (name, q) in &queries {
        let dim = q[0].len();
        let qv = MultiVec::new(q.iter().flatten().copied().collect(), q.len(), dim);
        let qn = qv.norms();
        let mut per_doc = Vec::new();
        for (r, (_, t)) in rows.iter().zip(&docs) {
            if r.dim as usize != dim {
                continue;
            }
            let s8 = maxsim_rows8(&qv, &qn, &r.tok8, dim);
            let flat: Vec<f32> = t.iter().flatten().copied().collect();
            let s32 = maxsim_f32(&qv, &qn, &flat, t.len(), dim);
            per_doc.push(json!({
                "id": r.id, "tok8": s8, "tok8_bits": format!("{:08x}", s8.to_bits()),
                "f32": s32, "f32_bits": format!("{:08x}", s32.to_bits()),
            }));
        }
        scores.push(json!({"name": name, "tokens": Value::Array(q.iter().map(|t| f32s(t)).collect()), "docs": per_doc}));
    }

    std::fs::create_dir_all(&out)?;
    std::fs::write(out.join("field.mvf"), &bytes)?;
    std::fs::write(out.join("multi.json"), serde_json::to_string_pretty(&multi_ref)? + "\n")?;
    let docs_json: Vec<Value> = docs
        .iter()
        .map(|(id, t)| json!({"id": id, "tokens": Value::Array(t.iter().map(|x| f32s(x)).collect())}))
        .collect();
    std::fs::write(out.join("docs.json"), serde_json::to_string_pretty(&json!({"namespace": NS, "field": FIELD, "docs": docs_json}))? + "\n")?;
    std::fs::write(out.join("scores.json"), serde_json::to_string_pretty(&Value::Array(scores))? + "\n")?;
    println!("{} bytes, {} docs, {} tokens, {} floats", bytes.len(), s.docs, s.tokens, s.floats);
    Ok(())
}
