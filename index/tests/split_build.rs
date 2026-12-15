//! A build split into plan, encode (per partition, through a stage directory, as other processes would) and
//! finish writes the bytes the one-process build writes, and refuses a stage that is not the whole build.

use std::collections::BTreeMap;
use std::path::Path;

use mvs_index::gen::{build, encode_partition, finish, plan, stage_read, stage_write, BuildOpts, Row};
use mvs_index::search::{search, Params};
use mvs_index::store::Store;

const DIM: usize = 64;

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

fn opts() -> BuildOpts {
    BuildOpts {
        keyword: vec!["label".into()],
        numeric: vec!["n".into()],
        partition_rows: 500,
        global: false,
        writer_uid: Some(7),
        ..Default::default()
    }
}

/// Every file under `dir`, by its path below it.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// Plan, encode each partition into `stage` (two "workers" taking alternate partitions), and return the rows
/// without their vectors, as `finish` takes them.
fn encode_into(stage: &Path, n: u64, o: &BuildOpts) -> (Vec<Row>, usize) {
    let rows: Vec<Row> = (0..n).map(row).collect();
    let flat: Vec<f32> = rows.iter().flat_map(|r| r.vector.iter().copied()).collect();
    let parts = plan(&flat, DIM, o);
    for worker in 0..2 {
        for (pid, members) in parts.iter().enumerate().filter(|(p, _)| p % 2 == worker) {
            let ids = members.iter().map(|&i| rows[i].id.clone()).collect();
            let v = members.iter().flat_map(|&i| rows[i].vector.iter().copied()).collect();
            let b = encode_partition(pid as u32, DIM, ids, v, o).unwrap();
            stage_write(stage, pid as u32, &b).unwrap();
        }
    }
    (rows.into_iter().map(|r| Row { vector: Vec::new(), ..r }).collect(), parts.len())
}

#[test]
fn a_split_build_writes_the_bytes_of_the_one_process_build() {
    let n = 4_000u64;
    let o = opts();
    let one = tempfile::tempdir().unwrap();
    let built = build(&Store::open(one.path().to_str().unwrap()).unwrap(), "ns_split", (0..n).map(row).collect(), &o).unwrap();
    assert!(built.partitions >= 4, "{built:?}");

    let stage = tempfile::tempdir().unwrap();
    let split = tempfile::tempdir().unwrap();
    let (rows, parts) = encode_into(stage.path(), n, &o);
    assert_eq!(parts, built.partitions);
    let store = Store::open(split.path().to_str().unwrap()).unwrap();
    let done = finish(&store, "ns_split", rows, DIM, stage_read(stage.path()).unwrap(), &o).unwrap();
    assert_eq!((done.gen_id.as_str(), done.rows, done.clusters, done.bytes), (built.gen_id.as_str(), built.rows, built.clusters, built.bytes));

    let (a, b) = (files(one.path()), files(split.path()));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (k, v) in &a {
        assert!(v == &b[k], "{k} differs between the two builds");
    }

    // And it answers: a query for a stored vector finds its row first.
    let p = Params { k: 5, budget: u64::MAX / 2, rerank: n as usize, ..Default::default() };
    let got = search(&store, "ns_split", "e", &vector(1234), None, &p).unwrap();
    assert_eq!(got.hits[0].id, "d1234");
}

#[test]
fn finish_refuses_a_stage_that_is_not_the_whole_build() {
    let n = 2_000u64;
    let o = opts();
    let stage = tempfile::tempdir().unwrap();
    let (rows, parts) = encode_into(stage.path(), n, &o);
    assert!(parts >= 3);
    let open = |d: &tempfile::TempDir| Store::open(d.path().to_str().unwrap()).unwrap();
    let strip = |rows: &[Row]| -> Vec<Row> {
        rows.iter().map(|r| Row { id: r.id.clone(), vector: Vec::new(), payload: r.payload.clone() }).collect()
    };

    // A partition's object cut short: its meta no longer describes it.
    let blk = stage.path().join("000001.blk");
    let whole = std::fs::read(&blk).unwrap();
    std::fs::write(&blk, &whole[..whole.len() - 1]).unwrap();
    let e = stage_read(stage.path()).err().expect("a cut object is refused").to_string();
    assert!(e.contains("not the one its meta records"), "{e}");
    std::fs::write(&blk, &whole).unwrap();

    // A partition missing.
    let mut built = stage_read(stage.path()).unwrap();
    built.remove(1);
    let d = tempfile::tempdir().unwrap();
    let e = finish(&open(&d), "ns_x", strip(&rows), DIM, built, &o).unwrap_err().to_string();
    assert!(e.contains("is missing from the staged objects"), "{e}");

    // A payload row the stage does not hold, and a stage row no payload has.
    let d = tempfile::tempdir().unwrap();
    let mut more = strip(&rows);
    more.push(Row { id: "extra".into(), vector: Vec::new(), payload: serde_json::Map::new() });
    let e = finish(&open(&d), "ns_x", more, DIM, stage_read(stage.path()).unwrap(), &o).unwrap_err().to_string();
    assert!(e.contains("the staged objects hold"), "{e}");
    let d = tempfile::tempdir().unwrap();
    let mut renamed = strip(&rows);
    renamed[0].id = "someone_else".into();
    let e = finish(&open(&d), "ns_x", renamed, DIM, stage_read(stage.path()).unwrap(), &o).unwrap_err().to_string();
    assert!(e.contains("which no payload row has"), "{e}");
    // Nothing was committed by any refused finish.
    assert!(files(d.path()).keys().all(|k| !k.contains("chain")), "{:?}", files(d.path()).keys().collect::<Vec<_>>());
}
