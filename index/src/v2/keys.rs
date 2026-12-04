//! The object key layout of design section 1.4, one function per key family,
//! so P1, P2, P3 and P5 cannot spell a key two ways.
//!
//! Keys are relative to the store's own prefix (`MVS_S3_PREFIX` /
//! `MVS_PREFIX`, the "plane prefix"): `ObjectStore` prepends it. Numbers are
//! zero-padded to 20 digits.
//!
//! A2: the chain, the WAL and
//! generation ids name their number newest-first, as `u64::MAX - n`
//! ([`desc`]), so a lexicographic LIST returns the newest entry first and a
//! one-page LIST answers "what is newest" however long the history is. Each
//! number still has exactly one key, so create-only puts fence as before.
//! Nothing on v2 was stored under the ascending names, so there is no reader
//! for them.

use super::types::{GenId, NamespaceId, Position};

/// `n` as a newest-first key segment: `u64::MAX - n`, 20 digits.
pub fn desc(n: u64) -> String {
    format!("{:020}", u64::MAX - n)
}

/// The number a [`desc`] segment names, or `None` for anything else.
pub fn undesc(digits: &str) -> Option<u64> {
    if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().map(|v| u64::MAX - v)
}

/// `pods/<writer uid, 32 hex>.json`: one serving pod's record, `{"pod_uid",
/// "addr"}`, written by the pod when it starts (an unconditional put; a uid is
/// one pod's). It lets a pod whose write was fenced name the holder's address
/// from the writer uid in the holder's commit header. Outside every
/// namespace's prefix; a stale record costs one failed dial.
pub fn pod_record(writer_uid: &[u8; 16]) -> String {
    format!("pods/{:032x}.json", u128::from_be_bytes(*writer_uid))
}

/// `ns/<namespace>/`: everything one namespace owns.
pub fn ns_prefix(ns: &NamespaceId) -> String {
    format!("ns/{}/", ns.as_str())
}

/// `ns/<namespace>/exists.json`, the namespace's existence record,
/// created once by whatever makes a namespace before its first commit or
/// generation (the converter's base, namespace creation). A read of a
/// namespace with no generation and no commit is `NOT_FOUND` unless this
/// exists.
pub fn exists_record(ns: &NamespaceId) -> String {
    format!("{}exists.json", ns_prefix(ns))
}

/// `ns/<namespace>/wal/`: the commit objects.
pub fn wal_prefix(ns: &NamespaceId) -> String {
    format!("{}wal/", ns_prefix(ns))
}

/// `ns/<namespace>/wal/<desc(commit)>.wal`, created with `put_if_absent`.
/// Newer commits sort first: a LIST of limit 1 is the latest position, and
/// the commits after `p` are exactly the keys that sort before
/// `wal_commit(p)`.
pub fn wal_commit(ns: &NamespaceId, commit: Position) -> String {
    format!("{}{}.wal", wal_prefix(ns), desc(commit.0))
}

/// The commit number of a name under [`wal_prefix`] (`<desc(commit)>.wal`,
/// or the full key). `None` for anything else, so a stray object is skipped
/// rather than read as a commit.
pub fn parse_wal_commit(name: &str) -> Option<Position> {
    let base = name.rsplit('/').next()?;
    undesc(base.strip_suffix(".wal")?).map(Position)
}

/// `ns/<namespace>/chain/`: the generation chain; the newest entry is current.
pub fn chain_prefix(ns: &NamespaceId) -> String {
    format!("{}chain/", ns_prefix(ns))
}

/// `ns/<namespace>/chain/<desc(gen_seq)>.json`, created with `put_if_absent`.
/// The current entry is the first key under [`chain_prefix`].
pub fn chain_entry(ns: &NamespaceId, gen_seq: u64) -> String {
    format!("{}{}.json", chain_prefix(ns), desc(gen_seq))
}

/// `ns/<namespace>/gen/<gen_id>/`.
pub fn gen_prefix(ns: &NamespaceId, gen: &GenId) -> String {
    format!("{}gen/{}/", ns_prefix(ns), gen.0)
}

/// `ns/<namespace>/gen/<gen_id>/meta.json`.
pub fn gen_meta(ns: &NamespaceId, gen: &GenId) -> String {
    format!("{}meta.json", gen_prefix(ns, gen))
}

/// `ns/<namespace>/blobs/`: write-once members, named with the generation
/// that first wrote them.
pub fn blobs_prefix(ns: &NamespaceId) -> String {
    format!("{}blobs/", ns_prefix(ns))
}

/// `ns/<namespace>/branch.json`: the create-only record a fork writes first
/// into an empty destination. Its presence
/// makes the namespace a branch: reads remap the source's ids, and the
/// namespace is served only once its WAL reaches the record's position.
pub fn branch_record(ns: &NamespaceId) -> String {
    format!("{}branch.json", ns_prefix(ns))
}

/// `ns/<namespace>/compactor.lease`.
pub fn compactor_lease(ns: &NamespaceId) -> String {
    format!("{}compactor.lease", ns_prefix(ns))
}

// ── Converter progress (S9, `convert/progress.rs`), all create-only, under
// `ns/<namespace>/convert/`. These strings are stored progress: changing one
// makes a converter forget a base or a catch-up range it already wrote.

/// `ns/<namespace>/convert/`.
pub fn convert_prefix(ns: &NamespaceId) -> String {
    format!("{}convert/", ns_prefix(ns))
}

/// `ns/<namespace>/convert/base-plan.json`.
pub fn convert_base_plan(ns: &NamespaceId) -> String {
    format!("{}base-plan.json", convert_prefix(ns))
}

/// `ns/<namespace>/convert/base-done.json`.
pub fn convert_base_done(ns: &NamespaceId) -> String {
    format!("{}base-done.json", convert_prefix(ns))
}

/// `ns/<namespace>/convert/intent/`.
pub fn convert_intent_prefix(ns: &NamespaceId) -> String {
    format!("{}intent/", convert_prefix(ns))
}

/// `ns/<namespace>/convert/intent/<commit:020>.json`.
pub fn convert_intent(ns: &NamespaceId, commit: Position) -> String {
    format!("{}{:020}.json", convert_intent_prefix(ns), commit.0)
}

/// `g-<desc(frontier)>-<writer uid 8 hex>` (section 6.0, A2): generation
/// directories under `gen/` list newest frontier first.
pub fn gen_id(frontier: Position, writer_uid: u32) -> GenId {
    GenId(format!("g-{}-{:08x}", desc(frontier.0), writer_uid))
}

// ── Segment families (P1, design section 7), moved here from
// `segment/keys.rs` so every piece spells a key one way. Field names and
// tantivy file names are one escaped key segment each.

/// A field name as one key segment: dots kept readable, `/` and anything else
/// unusual hex-escaped.
pub fn field_segment(field: &str) -> String {
    if field.is_empty() || field.bytes().all(|b| b == b'.') {
        // "", "." and ".." would name no directory or the parent one.
        return field
            .bytes()
            .map(|b| format!("%{b:02x}"))
            .collect::<String>()
            + "%00";
    }
    field
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02x}"),
        })
        .collect()
}

/// `ns/<namespace>` without the trailing slash.
pub fn ns_root(ns: &NamespaceId) -> String {
    ns_prefix(ns).trim_end_matches('/').to_string()
}

/// The frontier a generation id carries, if it is well formed.
pub fn gen_frontier(gen: &GenId) -> Option<Position> {
    let rest = gen.0.strip_prefix("g-")?;
    let (f, uid) = rest.split_once('-')?;
    if uid.len() != 8 || !uid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    undesc(f).map(Position)
}

/// The chain sequence a chain key names.
pub fn chain_seq(key: &str) -> Option<u64> {
    let name = key.rsplit('/').next()?;
    undesc(name.strip_suffix(".json")?)
}

/// The generation whose directory `key` is a member of
/// (`ns/<namespace>/gen/<gen_id>/<member>`), or `None` for any other key. A
/// carried keyword directory stays in the directory of the generation that
/// wrote it, so a generation can name a member of an older one.
pub fn gen_member_of(key: &str) -> Option<GenId> {
    let rest = key.strip_prefix("ns/")?;
    let (_, rest) = rest.split_once("/gen/")?;
    let (gid, member) = rest.split_once('/')?;
    let g = GenId(gid.to_string());
    (!member.is_empty() && gen_frontier(&g).is_some()).then_some(g)
}

/// `ns/<namespace>/gen/<gen_id>` without the trailing slash.
pub fn gen_root(ns: &NamespaceId, gen: &GenId) -> String {
    gen_prefix(ns, gen).trim_end_matches('/').to_string()
}

pub fn head_key(ns: &NamespaceId, gen: &GenId, field: &str) -> String {
    format!("{}/rr/{}/head.bin", gen_root(ns, gen), field_segment(field))
}

/// The fine rows of a two-level head, beside it.
pub fn fine_key(ns: &NamespaceId, gen: &GenId, field: &str) -> String {
    format!("{}/rr/{}/fine.bin", gen_root(ns, gen), field_segment(field))
}

pub fn blobs_root(ns: &NamespaceId) -> String {
    blobs_prefix(ns)
}

pub fn cluster_key(ns: &NamespaceId, field: &str, pid: u32, gen: &GenId) -> String {
    format!(
        "{}/blobs/rr/{}/{pid:06}-{}.blk",
        ns_root(ns),
        field_segment(field),
        gen.0
    )
}

/// Keyword postings directory of payload field `attr` under vector field
/// `field`.
pub fn attr_dir_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!(
        "{}/rr/{}/attr/{}.dir",
        gen_root(ns, gen),
        field_segment(field),
        field_segment(attr)
    )
}

pub fn attr_body_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!(
        "{}/blobs/rr/{}/attr/{}-{}.bin",
        ns_root(ns),
        field_segment(field),
        field_segment(attr),
        gen.0
    )
}

/// The code copies of the small values of keyword postings `attr` under `field`: their directory, beside the
/// keyword directory.
pub fn copies_dir_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!("{}/rr/{}/attr/{}.qdir", gen_root(ns, gen), field_segment(field), field_segment(attr))
}

/// The code copies' body.
pub fn copies_body_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!("{}/blobs/rr/{}/attr/{}-{}.qcp", ns_root(ns), field_segment(field), field_segment(attr), gen.0)
}

/// A copy of numeric postings' footer, under a key the generation id names, so a reader fetches it beside
/// `meta.json`.
pub fn num_footer_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!("{}/rr/{}/num/{}.foot", gen_root(ns, gen), field_segment(field), field_segment(attr))
}

pub fn num_key(ns: &NamespaceId, gen: &GenId, field: &str, attr: &str) -> String {
    format!(
        "{}/blobs/rr/{}/num/{}-{}.bin",
        ns_root(ns),
        field_segment(field),
        field_segment(attr),
        gen.0
    )
}

/// The sidecar of the delta that generation `gen` wrote for base partition
/// `base_pid` of `field` (`MVS_RRX1`).
pub fn delta_key(ns: &NamespaceId, field: &str, base_pid: u32, gen: &GenId) -> String {
    format!(
        "{}/blobs/rr/{}/delta/{base_pid:06}-{}.rrx",
        ns_root(ns),
        field_segment(field),
        gen.0
    )
}

/// One tantivy file of BM25 field `field`'s index first written by `gen`.
/// A multi-vector field's `MVS_MVF1` object, written by generation `gen`.
pub fn multi_key(ns: &NamespaceId, field: &str, gen: &GenId) -> String {
    format!(
        "{}/blobs/mv/{}/{}.mvf",
        ns_root(ns),
        field_segment(field),
        gen.0
    )
}

pub fn bm25_key(ns: &NamespaceId, field: &str, gen: &GenId, file: &str) -> String {
    format!(
        "{}/blobs/bm25/{}/{}/{}",
        ns_root(ns),
        field_segment(field),
        gen.0,
        field_segment(file)
    )
}

/// A payload run (`pst`) or id-index run (`idx`) of `level` first written by
/// `gen`. `part` numbers the runs one generation writes at one level (a base
/// merge may split its output); part 0 has the design's plain name.
pub fn run_key(
    ns: &NamespaceId,
    kind: crate::v2::segment::RunKind,
    level: u8,
    gen: &GenId,
    part: u32,
) -> String {
    let (dir, ext) = match kind {
        crate::v2::segment::RunKind::Payload => ("pay", "pst"),
        crate::v2::segment::RunKind::Ids => ("ids", "idx"),
    };
    if part == 0 {
        format!("{}/blobs/{dir}/{level}-{}.{ext}", ns_root(ns), gen.0)
    } else {
        format!("{}/blobs/{dir}/{level}-{}.{part}.{ext}", ns_root(ns), gen.0)
    }
}

/// `chain_entry` under the name the segment code uses.
pub use chain_entry as chain_key;
/// `gen_meta` under the name the segment code uses.
pub use gen_meta as meta_key;

#[cfg(test)]
mod tests {
    use super::*;

    fn ns() -> NamespaceId {
        NamespaceId::of("ns_4e062c9cb4")
    }

    #[test]
    fn keys_match_section_1_4() {
        let g = gen_id(Position(42), 0xab);
        assert_eq!(g.0, "g-18446744073709551573-000000ab");
        assert_eq!(
            wal_commit(&ns(), Position(7)),
            "ns/ns_4e062c9cb4/wal/18446744073709551608.wal"
        );
        assert_eq!(
            chain_entry(&ns(), 3),
            "ns/ns_4e062c9cb4/chain/18446744073709551612.json"
        );
        assert_eq!(
            gen_meta(&ns(), &g),
            "ns/ns_4e062c9cb4/gen/g-18446744073709551573-000000ab/meta.json"
        );
        assert_eq!(blobs_prefix(&ns()), "ns/ns_4e062c9cb4/blobs/");
        assert_eq!(branch_record(&ns()), "ns/ns_4e062c9cb4/branch.json");
        assert_eq!(compactor_lease(&ns()), "ns/ns_4e062c9cb4/compactor.lease");
    }

    #[test]
    fn convert_progress_keys_keep_their_stored_names() {
        assert_eq!(convert_prefix(&ns()), "ns/ns_4e062c9cb4/convert/");
        assert_eq!(
            convert_base_plan(&ns()),
            "ns/ns_4e062c9cb4/convert/base-plan.json"
        );
        assert_eq!(
            convert_base_done(&ns()),
            "ns/ns_4e062c9cb4/convert/base-done.json"
        );
        assert_eq!(
            convert_intent_prefix(&ns()),
            "ns/ns_4e062c9cb4/convert/intent/"
        );
        assert_eq!(
            convert_intent(&ns(), Position(12)),
            "ns/ns_4e062c9cb4/convert/intent/00000000000000000012.json"
        );
    }

    #[test]
    fn wal_names_parse_back_and_strays_do_not() {
        let k = wal_commit(&ns(), Position(123));
        assert_eq!(parse_wal_commit(&k), Some(Position(123)));
        assert_eq!(
            parse_wal_commit("18446744073709551606.wal"),
            Some(Position(9))
        );
        assert_eq!(parse_wal_commit("9.wal"), None);
        assert_eq!(parse_wal_commit("1844674407370955160x.wal"), None);
        assert_eq!(parse_wal_commit("18446744073709551606.tmp"), None);
        // Above u64::MAX: not a name this layout writes.
        assert_eq!(parse_wal_commit("99999999999999999999.wal"), None);
    }

    /// A2: the newest commit, chain entry and generation sort first, so a
    /// one-page LIST of limit 1 names it.
    #[test]
    fn newer_numbers_sort_first() {
        assert!(wal_commit(&ns(), Position(10)) < wal_commit(&ns(), Position(9)));
        assert!(wal_commit(&ns(), Position(1_000_000)) < wal_commit(&ns(), Position(1)));
        assert!(chain_entry(&ns(), 3_000) < chain_entry(&ns(), 2_999));
        assert!(gen_id(Position(8), 0).0 < gen_id(Position(7), 0xffff_ffff).0);
        for n in [0, 1, 9, 10, 99, 1 << 40, u64::MAX] {
            assert_eq!(undesc(&desc(n)), Some(n));
        }
    }
}

#[cfg(test)]
mod segment_key_tests {
    use super::*;
    use crate::v2::types::Position;

    #[test]
    fn gen_ids_round_trip_and_sort_by_frontier() {
        let a = gen_id(Position(7), 0xdead_beef);
        assert_eq!(a.0, "g-18446744073709551608-deadbeef");
        assert_eq!(gen_frontier(&a), Some(Position(7)));
        assert!(gen_id(Position(8), 0).0 < a.0);
        assert_eq!(gen_frontier(&GenId("g-7-x".into())), None);
    }

    #[test]
    fn field_names_stay_one_key_segment() {
        let ns = NamespaceId::of("ns_a");
        let g = gen_id(Position(1), 1);
        assert_eq!(
            head_key(&ns, &g, "a/b"),
            "ns/ns_a/gen/g-18446744073709551614-00000001/rr/a%2fb/head.bin"
        );
        assert_eq!(
            cluster_key(&ns, "..", 3, &g),
            "ns/ns_a/blobs/rr/%2e%2e%00/000003-g-18446744073709551614-00000001.blk"
        );
        assert!(meta_key(&ns, &g).starts_with(&gen_prefix(&ns, &g)));
        assert_eq!(chain_seq(&chain_key(&ns, 42)), Some(42));
    }

    #[test]
    fn a_generation_member_names_its_generation() {
        let ns = NamespaceId::of("ns_a");
        let g = gen_id(Position(9), 3);
        for k in [
            attr_dir_key(&ns, &g, "v", "brand"),
            head_key(&ns, &g, "v"),
            meta_key(&ns, &g),
        ] {
            assert_eq!(gen_member_of(&k), Some(g.clone()), "{k}");
        }
        for k in [
            cluster_key(&ns, "v", 1, &g),
            attr_body_key(&ns, &g, "v", "brand"),
            chain_key(&ns, 1),
            gen_prefix(&ns, &g),
            "ns/ns_a/gen/g-7-x/rr/v/head.bin".to_string(),
        ] {
            assert_eq!(gen_member_of(&k), None, "{k}");
        }
    }
}
