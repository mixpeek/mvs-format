//! Build a generation on a local directory, search it under every filter kind and after appends, and compare with
//! exact brute force.

use mvs_index::gen::{build, BuildOpts, Row};
use mvs_index::search::{latest, search, search_at, Filter, Params};
use mvs_index::store::Store;
use mvs_index::wal::{append, Op};

const DIM: usize = 64;

/// A deterministic vector: splitmix64 values in [-1, 1).
fn vector(seed: u64) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    (0..DIM)
        .map(|_| {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f32 / (1u64 << 52) as f32 - 1.0
        })
        .collect()
}

fn row(i: u64) -> Row {
    let mut payload = serde_json::Map::new();
    payload.insert("n".into(), serde_json::json!(i));
    payload.insert("label".into(), serde_json::json!(if i % 50 == 0 { "rare" } else if i % 2 == 0 { "even" } else { "odd" }));
    Row { id: format!("d{i}"), vector: vector(i), payload }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    d / (na * nb)
}

/// Exact top `k` ids among `rows` passing `keep`.
fn exact(rows: &[Row], q: &[f32], k: usize, keep: impl Fn(&Row) -> bool) -> Vec<String> {
    let mut s: Vec<(f32, &str)> = rows.iter().filter(|r| keep(r)).map(|r| (cosine(q, &r.vector), r.id.as_str())).collect();
    s.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    s.into_iter().take(k).map(|(_, id)| id.to_string()).collect()
}

fn ids(a: &mvs_index::search::Answer) -> Vec<String> {
    a.hits.iter().map(|h| h.id.clone()).collect()
}

fn overlap(a: &[String], b: &[String]) -> usize {
    a.iter().filter(|x| b.contains(x)).count()
}

#[test]
fn build_search_filter_append() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().to_str().unwrap()).unwrap();
    let n = 3_000;
    let rows: Vec<Row> = (0..n).map(row).collect();
    let opts = BuildOpts {
        keyword: vec!["label".into()],
        numeric: vec!["n".into()],
        partition_rows: 600,
        ..Default::default()
    };
    let built = build(&store, "ns_e2e", (0..n).map(row).collect(), &opts).unwrap();
    assert_eq!(built.rows, n as usize);
    assert!(built.partitions >= 2, "{built:?}");

    // A budget covering every code section and a rerank pool of every row is exact.
    let all = Params { k: 10, budget: u64::MAX / 2, rerank: n as usize, ..Default::default() };
    for qi in [7u64, 1234, 2999] {
        let q = vector(qi + 10_000);
        let got = search(&store, "ns_e2e", "e", &q, None, &all).unwrap();
        assert_eq!(ids(&got), exact(&rows, &q, 10, |_| true), "query {qi}");
        assert_eq!(got.reads.waves, 5, "LIST, chain entry, meta and head, codes, rerank");

        let f = Filter::Eq { field: "label".into(), value: "rare".into() };
        let got = search(&store, "ns_e2e", "e", &q, Some(&f), &all).unwrap();
        assert_eq!(got.matched, Some(60));
        assert_eq!(ids(&got), exact(&rows, &q, 10, |r| r.payload["label"] == "rare"));

        let f = Filter::Range { field: "n".into(), gte: Some(1000.0), lt: Some(1500.0) };
        let got = search(&store, "ns_e2e", "e", &q, Some(&f), &all).unwrap();
        assert_eq!(got.matched, Some(500));
        let want = exact(&rows, &q, 10, |r| (1000..1500).contains(&r.payload["n"].as_u64().unwrap()));
        assert_eq!(ids(&got), want);

        let f = Filter::Eq { field: "label".into(), value: "absent".into() };
        assert!(search(&store, "ns_e2e", "e", &q, Some(&f), &all).unwrap().hits.is_empty());
    }

    // A default budget still finds most of the exact answer.
    let q = vector(42_000);
    let got = search(&store, "ns_e2e", "e", &q, None, &Params::default()).unwrap();
    assert!(overlap(&ids(&got), &exact(&rows, &q, 10, |_| true)) >= 9);

    // Appends: a new row equal to the query wins; a deleted row and an overwritten row leave the answer.
    let target = exact(&rows, &q, 10, |_| true);
    let mut fresh = serde_json::Map::new();
    fresh.insert("label".into(), serde_json::json!("rare"));
    append(
        &store,
        "ns_e2e",
        &[
            Op::Upsert { id: "new".into(), vectors: vec![("e".into(), q.clone())], payload: fresh },
            Op::Delete { id: target[0].clone() },
        ],
    )
    .unwrap();
    let far: Vec<f32> = q.iter().map(|x| -x).collect();
    append(
        &store,
        "ns_e2e",
        &[Op::Upsert { id: target[1].clone(), vectors: vec![("e".into(), far)], payload: serde_json::Map::new() }],
    )
    .unwrap();
    let v = latest(&store, "ns_e2e").unwrap();
    assert_eq!(v.commit, 2);
    let got = search_at(&store, "ns_e2e", &v, "e", &q, None, &all).unwrap();
    let got = ids(&got);
    assert_eq!(got[0], "new");
    assert!(!got.contains(&target[0]) && !got.contains(&target[1]), "{got:?}");
    assert_eq!(&got[1..], &exact(&rows, &q, 11, |r| r.id != target[0] && r.id != target[1])[..9]);

    // The tail is filtered by its own payload.
    let f = Filter::Eq { field: "label".into(), value: "rare".into() };
    let got = search_at(&store, "ns_e2e", &v, "e", &q, Some(&f), &all).unwrap();
    assert_eq!(got.hits[0].id, "new");

    // An upsert merges into the row, as the shard's v2/write/apply.rs folds it: payload keys over the stored ones,
    // and a vector field the upsert leaves out keeps its stored vector.
    let rare_top = exact(&rows, &q, 3, |r| r.payload["label"] == "rare" && r.id != target[0] && r.id != target[1]);
    let mut tag = serde_json::Map::new();
    tag.insert("tag".into(), serde_json::json!("x"));
    let mut odd = serde_json::Map::new();
    odd.insert("label".into(), serde_json::json!("odd"));
    append(
        &store,
        "ns_e2e",
        &[
            Op::Upsert { id: target[2].clone(), vectors: vec![], payload: tag.clone() },
            Op::Upsert { id: rare_top[0].clone(), vectors: vec![], payload: odd },
        ],
    )
    .unwrap();
    let v = latest(&store, "ns_e2e").unwrap();
    let hyd = Params { hydrate: true, ..all.clone() };
    let got = search_at(&store, "ns_e2e", &v, "e", &q, None, &hyd).unwrap();
    let h = got.hits.iter().find(|h| h.id == target[2]).expect("an upsert without the field keeps its vector");
    let p = h.payload.as_ref().unwrap();
    assert_eq!((&p["tag"], &p["label"]), (&serde_json::json!("x"), &rows[target[2][1..].parse::<usize>().unwrap()].payload["label"]));
    let t1 = got.hits.iter().find(|h| h.id == target[1]);
    assert!(t1.is_none_or(|h| h.payload.as_ref().unwrap()["label"] == rows[target[1][1..].parse::<usize>().unwrap()].payload["label"]));
    // The filter judges the merged payload: a generation row the tail relabelled leaves, the rest stay.
    let got = ids(&search_at(&store, "ns_e2e", &v, "e", &q, Some(&f), &all).unwrap());
    assert_eq!(got[0], "new");
    assert!(!got.contains(&rare_top[0]), "{got:?}");
    assert_eq!(&got[1..3], &rare_top[1..3]);
    // A tail that makes a generation row match without rewriting its vector is refused, not answered short.
    let mut rare = serde_json::Map::new();
    rare.insert("label".into(), serde_json::json!("rare"));
    let plain = rows.iter().find(|r| r.payload["label"] == "even").unwrap().id.clone();
    append(&store, "ns_e2e", &[Op::Upsert { id: plain, vectors: vec![], payload: rare }]).unwrap();
    let v = latest(&store, "ns_e2e").unwrap();
    let small = Params { k: 3, rerank: 3, ..all.clone() };
    let e = search_at(&store, "ns_e2e", &v, "e", &q, Some(&f), &small).unwrap_err().to_string();
    assert!(e.contains("set the filtered key label"), "{e}");

    // A second writer of the same commit number is refused.
    let wal_key = format!("ns/ns_e2e/wal/{}.wal", mvs_index::v2::keys::desc(2));
    assert!(store.put_if_absent(&wal_key, vec![0]).is_err());
}

/// A generation may carry a keyword directory from an earlier one, under that generation's directory (spec A.2.2).
/// The reader reads it at meta.json's key after missing it at the key this generation's id names.
#[test]
fn a_carried_directory_is_read_at_meta_json_key() {
    use mvs_index::v2::segment::{ChainEntry, GenerationMeta, ObjRef};
    use xxhash_rust::xxh3::xxh3_64;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().to_str().unwrap()).unwrap();
    let rows: Vec<Row> = (0..1_200).map(row).collect();
    let opts = BuildOpts { keyword: vec!["label".into()], partition_rows: 400, ..Default::default() };
    build(&store, "ns_carry", (0..1_200).map(row).collect(), &opts).unwrap();
    let q = vector(77_000);
    let all = Params { k: 10, budget: u64::MAX / 2, rerank: 1_200, ..Default::default() };
    let f = Filter::Eq { field: "label".into(), value: "rare".into() };
    let before = search(&store, "ns_carry", "e", &q, Some(&f), &all).unwrap();

    // Move the directory and its copy directory to an earlier generation's keys and repoint meta.json and the
    // chain entry at them, as a carrying writer would have written it.
    let chain = store.list("ns/ns_carry/chain/").unwrap();
    let mut entry = ChainEntry::decode(&store.get(&chain[0]).unwrap()).unwrap();
    let mut meta = GenerationMeta::decode(&store.get(&entry.meta.key).unwrap()).unwrap();
    let part = meta.postings.get_mut("label").unwrap().parts.get_mut("e").unwrap();
    let mv = |o: &mut ObjRef| {
        let b = store.get(&o.key).unwrap();
        let key = o.key.replace(&format!("/gen/{}/", meta.gen_id.0), "/gen/g-older/");
        store.put(&key, b).unwrap();
        o.key = key;
    };
    mv(part.dir.as_mut().unwrap());
    mv(&mut part.copies.as_mut().unwrap().dir);
    let old_dir = format!("ns/ns_carry/gen/{}/rr/e/attr/label.dir", meta.gen_id.0);
    std::fs::remove_file(dir.path().join(&old_dir)).unwrap();
    std::fs::remove_file(dir.path().join(old_dir.replace(".dir", ".qdir"))).unwrap();
    let mb = meta.encode().unwrap();
    entry.meta.size = mb.len() as u64;
    entry.meta.xxh3 = xxh3_64(&mb);
    store.put(&entry.meta.key, mb).unwrap();
    store.put(&chain[0], entry.encode().unwrap()).unwrap();

    let after = search(&store, "ns_carry", "e", &q, Some(&f), &all).unwrap();
    assert_eq!(ids(&after), ids(&before));
    assert_eq!(ids(&after), exact(&rows, &q, 10, |r| r.payload["label"] == "rare"));
    assert_eq!(after.reads.waves, before.reads.waves + 1, "one wave for the carried directories");
}
