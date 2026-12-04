//! The head of one dense field (`MVS_RRH1`, design 7.3): centroids, the
//! cluster table, the frontier and the technique tags, in the bytes
//! `rangeread::format` writes today (version 4 one-level, version 5
//! two-level). What v2 adds:
//!
//! - The two-level form above [`TWO_LEVEL_ABOVE`] clusters: the head keeps one
//!   coarse centroid per cluster object and the fine rows live in `fine.bin`,
//!   read per group a query opens. A group is one object, so the compactor's
//!   partition size sets the branching factor (about 128 sub-clusters a
//!   group at 51,200-row partitions).
//! - Range-split reads: a head over [`HEAD_RANGE`] bytes is read as parallel
//!   ranged GETs of that size ([`ranges`]), each length-checked, and the
//!   whole is checked against `meta.json`'s xxh3 and the head's own digest.

use anyhow::Result;

use crate::rangeread::format::{self, Head, ObjectRef};
use crate::rangeread::tags::FieldTags;

use super::cluster::Placed;

/// Fields with more clusters than this get a two-level head.
pub const TWO_LEVEL_ABOVE: usize = 16_384;

/// The size of one ranged GET of a head or of fine rows.
pub const HEAD_RANGE: u64 = 1 << 20;

/// How an object's partition id is recorded in a head (the `src_key` slot,
/// which v2 heads have no partition blob for).
pub fn pid_tag(pid: u32) -> String {
    format!("pid/{pid}")
}

pub fn pid_of(o: &ObjectRef) -> Option<u32> {
    o.src_key.strip_prefix("pid/")?.parse().ok()
}

/// Assemble a head from the placed objects, in partition order.
pub fn assemble(dim: u32, metric: u32, frontier: u64, tags: FieldTags, placed: &[&Placed]) -> Head {
    let mut objects = Vec::with_capacity(placed.len());
    let mut clusters = Vec::new();
    let mut centroids = Vec::new();
    for (o, p) in placed.iter().enumerate() {
        objects.push(ObjectRef {
            key: p.obj.key.clone(),
            size: p.obj.size,
            xxh3: p.obj.xxh3,
            src_key: pid_tag(p.pid),
        });
        for (c, cent) in p.clusters.iter().zip(&p.centroids) {
            let mut c = c.clone();
            c.object = o as u32;
            clusters.push(c);
            centroids.extend_from_slice(cent);
        }
    }
    Head {
        dim,
        metric,
        default_nprobe: crate::rangeread::DEFAULT_NPROBE,
        frontier,
        objects,
        clusters,
        centroids,
        centroid_bits: crate::rangeread::CENTROID_BITS,
        tags,
        two_level: None,
    }
}

/// The head's bytes, and the fine rows when it is two-level.
pub fn encode(h: &Head, fine_key: &str, two_level_above: usize) -> (Vec<u8>, Option<Vec<u8>>) {
    if h.clusters.len() > two_level_above {
        let (head, fine) = format::encode_head_two_level(h, fine_key);
        (head, Some(fine))
    } else {
        (format::encode_head(h), None)
    }
}

/// Decode a head read whole.
pub fn decode(bytes: &[u8], field: &str) -> Result<Head> {
    format::decode_head_for(bytes, field)
}

/// The ranged GETs that read `size` bytes: `(offset, len)` of at most
/// [`HEAD_RANGE`] each.
pub fn ranges(size: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(size.div_ceil(HEAD_RANGE) as usize);
    let mut off = 0;
    while off < size {
        let len = HEAD_RANGE.min(size - off);
        out.push((off, len));
        off += len;
    }
    out
}

/// The partition-to-object map of a decoded head, and each object's placed
/// form (what a compactor carries forward unchanged). A two-level head needs
/// its fine rows (`fine`, the whole `fine.bin`) to name its clusters.
pub fn placed_from(h: &Head, fine: Option<&[u8]>) -> Result<Vec<Placed>> {
    let h = match (&h.two_level, fine) {
        (Some(_), Some(f)) => format::expand_two_level(h, f)?,
        (Some(_), None) => anyhow::bail!("a two-level head needs its fine rows to be carried"),
        (None, _) => h.clone(),
    };
    let mut out: Vec<Placed> = Vec::with_capacity(h.objects.len());
    for o in &h.objects {
        let pid = pid_of(o)
            .ok_or_else(|| anyhow::anyhow!("head object {} carries no partition id", o.key))?;
        out.push(Placed {
            pid,
            obj: super::meta::ObjRef {
                key: o.key.clone(),
                size: o.size,
                xxh3: o.xxh3,
            },
            clusters: Vec::new(),
            centroids: Vec::new(),
        });
    }
    for (c, cl) in h.clusters.iter().enumerate() {
        let p = out
            .get_mut(cl.object as usize)
            .ok_or_else(|| anyhow::anyhow!("cluster {c} names object {}", cl.object))?;
        let mut cl = cl.clone();
        cl.object = 0;
        p.clusters.push(cl);
        p.centroids.push(h.centroid(c).to_vec());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Coordinator R13, the companion of the read trace fixture's
    /// `two_level_above: 16` (server/CLAUDE.md's hand-set fixture rule):
    /// `encode` is pure, and production's default threshold takes the
    /// two-level branch for a head of 16,385 clusters as the fixture's 16
    /// does for 17, and neither does for one cluster fewer.
    #[test]
    fn the_default_threshold_splits_a_head_where_the_fixtures_does() {
        let head = |n: usize| Head {
            dim: 2,
            metric: crate::rangeread::format::METRIC_COSINE,
            default_nprobe: 1,
            frontier: 1,
            objects: vec![ObjectRef {
                key: "blobs/rr/o".into(),
                size: 1,
                xxh3: 0,
                src_key: pid_tag(0),
            }],
            clusters: vec![
                format::ClusterRef {
                    object: 0,
                    code_off: 0,
                    code_len: 0,
                    ids_off: 0,
                    ids_len: 0,
                    sq_off: 0,
                    sq_len: 0,
                    rerank_off: 0,
                    row_bytes: 0,
                    n: 1,
                    code_xxh3: 0,
                };
                n
            ],
            centroids: vec![0.5; n * 2],
            centroid_bits: crate::rangeread::CENTROID_BITS,
            tags: FieldTags::current_for(2),
            two_level: None,
        };
        assert_eq!(TWO_LEVEL_ABOVE, 16_384);
        for (above, at) in [(TWO_LEVEL_ABOVE, 16_385), (16, 17)] {
            assert!(
                encode(&head(at), "fine", above).1.is_some(),
                "{at} clusters above {above}: two-level"
            );
            assert!(
                encode(&head(at - 1), "fine", above).1.is_none(),
                "{} clusters at {above}: one level",
                at - 1
            );
        }
    }

    #[test]
    fn ranges_cover_the_object_in_one_mib_steps() {
        assert!(ranges(0).is_empty());
        assert_eq!(ranges(10), vec![(0, 10)]);
        let r = ranges(3 * HEAD_RANGE + 7);
        assert_eq!(r.len(), 4);
        assert_eq!(r[3], (3 * HEAD_RANGE, 7));
        assert_eq!(r.iter().map(|x| x.1).sum::<u64>(), 3 * HEAD_RANGE + 7);
    }
}
