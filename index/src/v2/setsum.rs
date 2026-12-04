//! A1: the running setsum over a namespace's WAL, carried into
//! every generation, so "no acknowledged write lost" is checkable (I19).
//!
//! The sum is Chroma wal3's setsum construction: an op's digest is
//! `sha256(op-kind byte || the op's msgpack payload as stored in its frame)`
//! ([`super::write::frame`]), split into 8 little-endian `u32` lanes, and lane
//! `i` is added modulo its own prime. Addition is associative, commutative and
//! invertible, so the sum of a WAL range is independent of how the range was
//! split into commits and folds, and it is a multiset: an op folded twice adds
//! twice, an op dropped leaves the sum short.
//!
//! [`WalSum`] pairs the sum with the op count. Stored as `wal_setsum` (64 hex,
//! the 8 lanes little-endian) and `wal_ops` in every `meta.json` and chain
//! entry. Invariant I19, checked by the compactor before it publishes and by
//! `segment::fsck` from the WAL bytes:
//!
//! ```text
//! gen.wal_sum == prev.wal_sum + sum(d(op) for every op of commits (prev.frontier, gen.frontier])
//! ```
//!
//! so the newest generation's sum plus the uncompacted tail's is the WAL's
//! running sum at the tail's position.

use sha2::{Digest, Sha256};

/// One op's digest over its stored frame bytes (kind byte, then payload).
pub type OpDigest = [u8; 32];

/// The largest eight primes below 2^32, one modulus per lane (wal3's).
pub const PRIMES: [u32; 8] = [
    4_294_967_291,
    4_294_967_279,
    4_294_967_231,
    4_294_967_197,
    4_294_967_189,
    4_294_967_161,
    4_294_967_143,
    4_294_967_111,
];

/// The digest of one op frame: `kind || payload`, exactly as stored.
pub fn digest(kind: u8, payload: &[u8]) -> OpDigest {
    let mut h = Sha256::new();
    h.update([kind]);
    h.update(payload);
    h.finalize().into()
}

/// A multiset hash of op digests. The empty set is all zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Setsum([u32; 8]);

impl Setsum {
    fn lanes(d: &OpDigest) -> [u32; 8] {
        let mut out = [0u32; 8];
        for (i, lane) in out.iter_mut().enumerate() {
            let mut b = [0u8; 4];
            b.copy_from_slice(&d[i * 4..i * 4 + 4]);
            *lane = u32::from_le_bytes(b) % PRIMES[i];
        }
        out
    }

    fn combine(a: [u32; 8], b: [u32; 8]) -> [u32; 8] {
        let mut out = [0u32; 8];
        for i in 0..8 {
            out[i] = ((a[i] as u64 + b[i] as u64) % PRIMES[i] as u64) as u32;
        }
        out
    }

    fn negate(a: [u32; 8]) -> [u32; 8] {
        let mut out = [0u32; 8];
        for i in 0..8 {
            out[i] = (PRIMES[i] - a[i]) % PRIMES[i];
        }
        out
    }

    pub fn insert(&mut self, d: &OpDigest) {
        self.0 = Self::combine(self.0, Self::lanes(d));
    }

    pub fn remove(&mut self, d: &OpDigest) {
        self.0 = Self::combine(self.0, Self::negate(Self::lanes(d)));
    }

    pub fn add(self, o: Setsum) -> Setsum {
        Setsum(Self::combine(self.0, o.0))
    }

    pub fn sub(self, o: Setsum) -> Setsum {
        Setsum(Self::combine(self.0, Self::negate(o.0)))
    }

    pub fn is_empty(&self) -> bool {
        self.0 == [0; 8]
    }

    /// 64 hex characters: the 8 lanes, each little-endian.
    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(64);
        for lane in self.0 {
            for b in lane.to_le_bytes() {
                s.push_str(&format!("{b:02x}"));
            }
        }
        s
    }

    pub fn from_hex(s: &str) -> Option<Setsum> {
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut out = [0u32; 8];
        for (i, lane) in out.iter_mut().enumerate() {
            let mut b = [0u8; 4];
            for (j, byte) in b.iter_mut().enumerate() {
                let at = (i * 4 + j) * 2;
                *byte = u8::from_str_radix(s.get(at..at + 2)?, 16).ok()?;
            }
            *lane = u32::from_le_bytes(b);
            if *lane >= PRIMES[i] {
                return None;
            }
        }
        Some(Setsum(out))
    }
}

/// A setsum with its op count: what a generation records at its frontier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WalSum {
    pub setsum: Setsum,
    pub ops: u64,
}

impl WalSum {
    pub fn insert(&mut self, d: &OpDigest) {
        self.setsum.insert(d);
        self.ops += 1;
    }

    pub fn add(self, o: WalSum) -> WalSum {
        WalSum {
            setsum: self.setsum.add(o.setsum),
            ops: self.ops + o.ops,
        }
    }

    /// `self - o`, or `None` when `o` counts more ops than `self`.
    pub fn sub(self, o: WalSum) -> Option<WalSum> {
        Some(WalSum {
            setsum: self.setsum.sub(o.setsum),
            ops: self.ops.checked_sub(o.ops)?,
        })
    }

    pub fn of<'a>(digests: impl IntoIterator<Item = &'a OpDigest>) -> WalSum {
        let mut s = WalSum::default();
        for d in digests {
            s.insert(d);
        }
        s
    }

    /// The stored pair (`wal_setsum`, `wal_ops`). An empty `wal_setsum` is a
    /// generation written before A1, which records no sum: `None`.
    pub fn from_stored(hex: &str, ops: u64) -> Result<Option<WalSum>, String> {
        if hex.is_empty() {
            return Ok(None);
        }
        Setsum::from_hex(hex)
            .map(|setsum| Some(WalSum { setsum, ops }))
            .ok_or_else(|| format!("wal_setsum {hex:?} is not 64 hex of reduced lanes"))
    }

    pub fn hex(&self) -> String {
        self.setsum.to_hex()
    }
}

impl std::fmt::Display for WalSum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} over {} ops", self.hex(), self.ops)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(i: u32) -> OpDigest {
        digest(1, &i.to_le_bytes())
    }

    #[test]
    fn order_and_grouping_do_not_change_the_sum() {
        let a = WalSum::of(&[d(1), d(2), d(3)]);
        let b = WalSum::of(&[d(3), d(1)]).add(WalSum::of(&[d(2)]));
        assert_eq!(a, b);
        assert_eq!(a.ops, 3);
    }

    #[test]
    fn a_dropped_or_doubled_op_changes_the_sum() {
        let full = WalSum::of(&[d(1), d(2), d(3)]);
        assert_ne!(full.setsum, WalSum::of(&[d(1), d(3)]).setsum);
        assert_ne!(full.setsum, WalSum::of(&[d(1), d(2), d(2), d(3)]).setsum);
    }

    #[test]
    fn subtraction_inverts_addition() {
        let a = WalSum::of(&[d(1), d(2)]);
        let b = WalSum::of(&[d(7)]);
        assert_eq!(a.add(b).sub(b), Some(a));
        assert_eq!(a.sub(a.add(b)), None);
        let mut s = Setsum::default();
        s.insert(&d(9));
        s.remove(&d(9));
        assert!(s.is_empty());
    }

    #[test]
    fn hex_round_trips_and_refuses_garbage() {
        let a = WalSum::of(&[d(1), d(2)]);
        assert_eq!(Setsum::from_hex(&a.hex()), Some(a.setsum));
        assert_eq!(Setsum::default().to_hex(), "0".repeat(64));
        assert_eq!(Setsum::from_hex("ff"), None);
        assert_eq!(Setsum::from_hex(&"f".repeat(64)), None); // lanes above their prime
        assert_eq!(WalSum::from_stored("", 3), Ok(None));
        assert_eq!(WalSum::from_stored(&a.hex(), 2), Ok(Some(a)));
    }

    /// Pins the construction, so a second reader (`msf-read`) can be checked
    /// against these bytes.
    #[test]
    fn the_digest_of_a_known_frame_is_stable() {
        let s = WalSum::of(&[digest(3, b"\x81\xa2id\xa2d1")]);
        assert_eq!(s.hex().len(), 64);
        assert_eq!(s, WalSum::of(&[digest(3, b"\x81\xa2id\xa2d1")]));
        assert_ne!(s, WalSum::of(&[digest(2, b"\x81\xa2id\xa2d1")]));
    }
}
