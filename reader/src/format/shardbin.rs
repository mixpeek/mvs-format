//! `shard.bin` and its checksum trailer, MSF-SPEC § 3.2.
//!
//! The image opens with magic `MVS_SNAP`. Integrity is an INLINE TRAILER of
//! exactly 41 bytes: `MVS_CSUM` (8) + algo byte (1 = SHA-256) + the 32-byte
//! digest of everything before the trailer. There is no sidecar object, so a
//! validator verifies the trailer directly. This is invariant I6.

use anyhow::{bail, Result};
use sha2::{Digest, Sha256};

pub const IMAGE_MAGIC: &[u8; 8] = b"MVS_SNAP";
pub const TRAILER_MAGIC: &[u8; 8] = b"MVS_CSUM";
pub const TRAILER_LEN: usize = 41;
pub const ALGO_SHA256: u8 = 1;

/// What a checksum verification concluded.
///
/// THREE-VALUED ON PURPOSE. "No trailer present" is not a pass and is not a
/// failure: format version 2 is the with-checksum generation, so an older image
/// legitimately has none, and collapsing that into `Ok` would report an
/// unverified image as verified. Every place in this repo that made a capability
/// gap look like health had to be fixed later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksumVerdict {
    /// Trailer present and the digest matches.
    Verified,
    /// Trailer present and the digest does NOT match.
    Mismatch,
    /// No trailer. Pre-checksum generation, or truncated.
    Absent,
}

pub fn verify(bytes: &[u8]) -> Result<ChecksumVerdict> {
    if bytes.len() < IMAGE_MAGIC.len() {
        bail!("shard.bin is {} bytes, shorter than its magic", bytes.len());
    }
    if &bytes[..8] != IMAGE_MAGIC {
        bail!(
            "shard.bin magic is {:?}, expected MVS_SNAP",
            String::from_utf8_lossy(&bytes[..8])
        );
    }
    if bytes.len() < TRAILER_LEN {
        return Ok(ChecksumVerdict::Absent);
    }
    let split = bytes.len() - TRAILER_LEN;
    let trailer = &bytes[split..];
    if &trailer[..8] != TRAILER_MAGIC {
        return Ok(ChecksumVerdict::Absent);
    }
    if trailer[8] != ALGO_SHA256 {
        bail!(
            "shard.bin checksum trailer declares algo {}, this reader implements only \
             {ALGO_SHA256} (SHA-256) — refusing rather than reporting an unverified image \
             as verified",
            trailer[8]
        );
    }
    let mut h = Sha256::new();
    h.update(&bytes[..split]);
    let got = h.finalize();
    Ok(if got.as_slice() == &trailer[9..] {
        ChecksumVerdict::Verified
    } else {
        ChecksumVerdict::Mismatch
    })
}
