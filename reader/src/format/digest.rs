//! Member digest footer, MSF-SPEC § 3.10.
//!
//! Component members (dense manifests, partition blobs, `payloads.bin` and its
//! deltas, `keyword_indexes.bin`, `namespace_index.bin`) may end in a fixed
//! 40-byte footer that records an xxh3-64 digest of every byte in front of it:
//!
//! ```text
//! off len field
//! 0   4   0x184D2A5D   zstd skippable-frame magic, little-endian
//! 4   4   32           skippable frame content size, u32le
//! 8   8   "MVS_DGST"   tag
//! 16  1   1            footer version
//! 17  1   1            algorithm: xxh3-64, seed 0
//! 18  6   0            reserved
//! 24  8   body_len     u64le, bytes in front of the footer
//! 32  8   digest       u64le, xxh3-64 of those bytes
//! ```
//!
//! A footer is recognised only when the magic, the frame size, the tag AND a
//! `body_len` equal to the object length minus 40 all agree. An object without
//! one is a member written before § 3.10 or with the writer's switch off, and it
//! parses exactly as before: ABSENT is not a failure and not a pass.
//!
//! Written from the spec, not shared with the shard, for the reason `lib.rs`
//! gives: a shared implementation agrees with the writer by construction.

use xxhash_rust::xxh3::xxh3_64;

pub const FOOTER_LEN: usize = 40;
pub const SKIPPABLE_MAGIC: [u8; 4] = [0x5D, 0x2A, 0x4D, 0x18];
pub const FRAME_CONTENT_LEN: u32 = 32;
pub const TAG: &[u8; 8] = b"MVS_DGST";
pub const FOOTER_VERSION: u8 = 1;
pub const ALGO_XXH3_64: u8 = 1;

/// What the footer check concluded. Four-valued, and each value is a different
/// operational fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestVerdict {
    /// Footer present and the body hashes to the recorded digest.
    Verified,
    /// Footer present and the body does NOT hash to it: damaged in transit or
    /// at rest.
    Mismatch { recorded: u64, computed: u64 },
    /// No footer. Written before § 3.10, or with the writer's switch off.
    Absent,
    /// A footer this reader recognises but cannot check (unknown version or
    /// algorithm). Not a pass.
    Unsupported { version: u8, algo: u8 },
}

impl DigestVerdict {
    /// A verdict that must be reported as a failure.
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            DigestVerdict::Mismatch { .. } | DigestVerdict::Unsupported { .. }
        )
    }
}

/// An object split into the body a format parser reads and the footer verdict.
#[derive(Debug)]
pub struct Opened<'a> {
    pub body: &'a [u8],
    pub verdict: DigestVerdict,
}

/// Split and check. The body is the whole object when there is no footer, and
/// the bytes in front of the footer otherwise, INCLUDING when the digest does
/// not verify: the caller decides whether to parse a body it now knows is
/// damaged, and fsck does, so the other invariants still report on it.
pub fn open(bytes: &[u8]) -> Opened<'_> {
    let n = bytes.len();
    if n < FOOTER_LEN {
        return Opened {
            body: bytes,
            verdict: DigestVerdict::Absent,
        };
    }
    let (body, f) = bytes.split_at(n - FOOTER_LEN);
    let frame = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
    let body_len = u64::from_le_bytes([f[24], f[25], f[26], f[27], f[28], f[29], f[30], f[31]]);
    if f[0..4] != SKIPPABLE_MAGIC
        || frame != FRAME_CONTENT_LEN
        || &f[8..16] != TAG
        || body_len != body.len() as u64
    {
        return Opened {
            body: bytes,
            verdict: DigestVerdict::Absent,
        };
    }
    if f[16] != FOOTER_VERSION || f[17] != ALGO_XXH3_64 {
        return Opened {
            body,
            verdict: DigestVerdict::Unsupported {
                version: f[16],
                algo: f[17],
            },
        };
    }
    let recorded = u64::from_le_bytes([f[32], f[33], f[34], f[35], f[36], f[37], f[38], f[39]]);
    let computed = xxh3_64(body);
    Opened {
        body,
        verdict: if computed == recorded {
            DigestVerdict::Verified
        } else {
            DigestVerdict::Mismatch { recorded, computed }
        },
    }
}

/// Append a footer. For fixtures and for tools that re-emit a member; the
/// reader side never needs it.
pub fn seal(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + FOOTER_LEN);
    out.extend_from_slice(body);
    out.extend_from_slice(&SKIPPABLE_MAGIC);
    out.extend_from_slice(&FRAME_CONTENT_LEN.to_le_bytes());
    out.extend_from_slice(TAG);
    out.push(FOOTER_VERSION);
    out.push(ALGO_XXH3_64);
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&xxh3_64(body).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// shard-rs pins the same constant for the same input, so the writer and
    /// this reader agree on the algorithm by value, not by sharing code.
    #[test]
    fn xxh3_64_seed_0_anchor() {
        assert_eq!(xxh3_64(b"msf-member-digest-anchor"), 0x716c_44c2_b492_a6a4);
    }

    #[test]
    fn verdicts() {
        let body = b"a member body".to_vec();
        let sealed = seal(&body);
        let o = open(&sealed);
        assert_eq!(o.verdict, DigestVerdict::Verified);
        assert_eq!(o.body, body.as_slice());

        let o = open(&body);
        assert_eq!(o.verdict, DigestVerdict::Absent);
        assert_eq!(o.body, body.as_slice());

        let mut bad = sealed.clone();
        bad[2] ^= 0x04;
        let o = open(&bad);
        assert!(matches!(o.verdict, DigestVerdict::Mismatch { .. }));
        assert_eq!(o.body.len(), body.len());

        let mut future = sealed;
        let v = future.len() - FOOTER_LEN + 16;
        future[v] = 9;
        assert_eq!(
            open(&future).verdict,
            DigestVerdict::Unsupported {
                version: 9,
                algo: 1
            }
        );
    }

    #[test]
    fn a_tail_whose_length_disagrees_is_not_a_footer() {
        let mut sealed = seal(b"xyz");
        sealed.insert(0, 0);
        assert_eq!(open(&sealed).verdict, DigestVerdict::Absent);
    }
}
