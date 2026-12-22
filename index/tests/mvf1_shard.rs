//! conformance/mvf1, written by the MVS shard's own code: this crate's MVS_MVF1 codec writes the same object from
//! the same tokens, reads it back exactly, and gives the shard's MaxSim scores bit for bit (spec B.10).

use mvs_index::v2::segment::multi::{decode, encode, maxsim_f32, maxsim_rows8, DocRows};
use serde_json::Value;

fn case(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance/mvf1").join(name)
}

fn tokens(v: &Value) -> Vec<Vec<f32>> {
    v.as_array().unwrap().iter().map(|t| t.as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect()).collect()
}

#[test]
fn the_shard_fixture_encodes_decodes_and_scores_identically() {
    let docs: Value = serde_json::from_slice(&std::fs::read(case("docs.json")).unwrap()).unwrap();
    let want = std::fs::read(case("field.mvf")).unwrap();
    let mut rows: Vec<DocRows> =
        docs["docs"].as_array().unwrap().iter().map(|d| DocRows::encode(d["id"].as_str().unwrap(), &tokens(&d["tokens"])).unwrap()).collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    let (bytes, sections) = encode(&rows).unwrap();
    assert_eq!(bytes, want, "MVS_MVF1 bytes differ from the shard's");
    assert_eq!(decode(&bytes, &sections).unwrap(), rows);

    let scores: Value = serde_json::from_slice(&std::fs::read(case("scores.json")).unwrap()).unwrap();
    let mut checked = 0;
    for q in scores.as_array().unwrap() {
        let qt: Vec<f32> = tokens(&q["tokens"]).into_iter().flatten().collect();
        for d in q["docs"].as_array().unwrap() {
            let r = rows.iter().find(|r| r.id == d["id"].as_str().unwrap()).unwrap();
            let dim = r.dim as usize;
            let bits = |k: &str| u32::from_str_radix(d[k].as_str().unwrap(), 16).unwrap();
            let f32_rows: Vec<f32> = r.tokens().into_iter().flatten().collect();
            assert_eq!(maxsim_f32(&qt, &f32_rows, dim).to_bits(), bits("f32_bits"), "{} f32", q["name"]);
            assert_eq!(maxsim_rows8(&qt, &r.tok8, dim).to_bits(), bits("tok8_bits"), "{} tok8", q["name"]);
            checked += 1;
        }
    }
    assert!(checked >= 10);
}
