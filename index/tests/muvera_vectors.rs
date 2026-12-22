//! conformance/muvera/vectors.json, written by python/mvs/muvera.py: this crate's encodings must equal them bit for
//! bit (spec B.10.7).

use mvs_index::muvera::{Params, Tables};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn f32s(s: &str) -> Vec<f32> {
    unhex(s).chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

#[test]
fn every_case_matches_the_python_reference_bit_for_bit() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../conformance/muvera/vectors.json");
    let cases: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(cases.len() >= 8);
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(c["params"]["technique"], "muvera");
        assert_eq!(c["params"]["version"], 1);
        let p: Params = serde_json::from_value(c["params"].clone()).unwrap();
        let t = Tables::new(&p).unwrap();
        let tokens = f32s(c["tokens"]["f32le"].as_str().unwrap());
        for (key, query) in [("query", true), ("document", false)] {
            let want = f32s(c[key].as_str().unwrap());
            let got = t.fde(&tokens, query).unwrap();
            assert_eq!(got.len(), want.len(), "case {i} {key}");
            for (j, (a, b)) in got.iter().zip(&want).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "case {i} {key} coordinate {j}: {a} vs {b}");
            }
        }
    }
}
