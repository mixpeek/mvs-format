//! Partition manifest, MSF-SPEC § 3.3.
//!
//! `LIRE_MN\0` + five zero bytes + a version byte (16-byte magic), then
//! `header_len: u32le`, then a JSON header.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const MAGIC_LEN: usize = 16;
pub const MAGIC_PREFIX: &[u8] = b"LIRE_MN\0";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ManifestHeader {
    #[serde(default)]
    pub dim: u32,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub total_points: Option<u64>,
    #[serde(default)]
    pub partition_count: Option<u64>,
    /// Blob basenames, exactly `{id:06}.bin`, sorted.
    ///
    /// `None` means the key is ABSENT, and § 3.3 is explicit that such a
    /// manifest is UNVERIFIABLE, never "declares nothing". the by-name partition declaration made the
    /// declaration by-name precisely so a filename-set diff catches a vanished
    /// blob that a count check passes, so an absent list removes the check
    /// rather than passing it.
    #[serde(default)]
    pub partition_files: Option<Vec<String>>,
    #[serde(default)]
    pub pq_m: Option<u32>,
    #[serde(default)]
    pub pq_nbits: Option<u32>,
    #[serde(default)]
    pub rabitq: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub version: u8,
    pub header: ManifestHeader,
}

pub fn parse(bytes: &[u8]) -> Result<Manifest> {
    if bytes.len() < MAGIC_LEN + 4 {
        bail!(
            "manifest is {} bytes, too short for the {MAGIC_LEN}-byte magic plus header_len",
            bytes.len()
        );
    }
    if &bytes[..MAGIC_PREFIX.len()] != MAGIC_PREFIX {
        bail!(
            "manifest magic is {:?}, expected LIRE_MN\\0",
            String::from_utf8_lossy(&bytes[..MAGIC_PREFIX.len().min(bytes.len())])
        );
    }
    let version = bytes[MAGIC_LEN - 1];
    let header_len = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let start = MAGIC_LEN + 4;
    let end = start
        .checked_add(header_len)
        .context("manifest header_len overflows")?;
    if end > bytes.len() {
        bail!(
            "manifest declares a {header_len}-byte header but only {} bytes follow the envelope",
            bytes.len() - start
        );
    }
    let header: ManifestHeader =
        serde_json::from_slice(&bytes[start..end]).context("manifest JSON header did not parse")?;
    Ok(Manifest { version, header })
}
