//! The shared types of MVS v2: namespace and generation ids, positions, block references and WAL ops.
//!
//! Two names section 6.0 uses without defining are defined here as the
//! smallest types that carry what today's WAL carries: [`VectorData`] (today's
//! `NamedVector` values, plus the sparse and multi-vector shapes the shard
//! already serves) and [`FilterJson`] (the API's filter JSON, verbatim, as
//! today's `WalOp::DeleteByFilter` stores it).
//!
//! Invariants (section 6.0):
//! - a [`Position`] is assigned only by a successful create-only put;
//! - a [`BlockRef`]'s digest is checked before its bytes are used;
//! - every [`Refusal`] maps to gRPC `UNAVAILABLE` (retryable) except
//!   [`RefusalCode::UnknownTag`], which maps to `FAILED_PRECONDITION`.

use serde::{Deserialize, Serialize};

/// The API's namespace id, used verbatim in object keys (`ns/<id>/...`,
/// `dirty/<id>`).
///
///
/// every tenant on a plane shares one bucket and one credential set, so
/// isolation between namespaces is the key prefix alone. An id holding `/`
/// could land under another namespace's prefix, and a recursive LIST or the
/// marker scan would then cross tenants; `.` and `..` are path traversal on
/// the filesystem store. So the id is validated on construction, inside MVS,
/// whatever its source (a request header, a request field, a converter's
/// source data, deserialized bytes): 1 to [`NAMESPACE_ID_MAX_LEN`] characters
/// from `[A-Za-z0-9_-]`. The API issues `ns_` plus hex, which this admits.
/// The field is private, so no code path can hold an unchecked id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NamespaceId(String);

/// The longest namespace id MVS accepts.
pub const NAMESPACE_ID_MAX_LEN: usize = 128;

/// A namespace id MVS refuses, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidNamespaceId {
    pub why: &'static str,
}

impl std::fmt::Display for InvalidNamespaceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid namespace id: {} (allowed: 1 to {NAMESPACE_ID_MAX_LEN} characters from A-Z a-z 0-9 _ -)",
            self.why
        )
    }
}

impl std::error::Error for InvalidNamespaceId {}

impl NamespaceId {
    /// A validated namespace id (see the type doc).
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidNamespaceId> {
        let id = id.into();
        let why = if id.is_empty() {
            Some("empty")
        } else if id.len() > NAMESPACE_ID_MAX_LEN {
            Some("too long")
        } else if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            Some("a character outside A-Z a-z 0-9 _ -")
        } else {
            None
        };
        match why {
            Some(why) => Err(InvalidNamespaceId { why }),
            None => Ok(Self(id)),
        }
    }

    /// [`Self::new`] for an id the code itself spells (a literal, a test
    /// fixture). Panics on an invalid id rather than holding one; never call
    /// it on input.
    pub fn of(id: impl Into<String>) -> Self {
        let id = id.into();
        match Self::new(id.clone()) {
            Ok(ns) => ns,
            Err(e) => panic!("{e}: {id:?}"),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NamespaceId {
    type Error = InvalidNamespaceId;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(id)
    }
}

impl From<NamespaceId> for String {
    fn from(ns: NamespaceId) -> Self {
        ns.0
    }
}

impl std::fmt::Display for NamespaceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Commit number within a namespace, dense from 1. `Position(0)` means
/// "nothing committed yet" and is never the number of a commit.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Position(pub u64);

/// S3b: the operation id a client mints for one write call and sends on
/// every attempt of it as `x-mvs-op-id`, 32 lowercase hex characters. The
/// commit that carries the call records it, so a retry of a call that
/// committed is answered with that commit's position and commits nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpId(pub [u8; 16]);

impl OpId {
    /// Exactly 32 lowercase hex characters, as the router mints them.
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != 32 || !b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u128::from_str_radix(s, 16)
            .ok()
            .map(|v| Self(v.to_be_bytes()))
    }
}

impl std::fmt::Display for OpId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:032x}", u128::from_be_bytes(self.0))
    }
}

/// A generation id: `g-<frontier:020>-<writer uid 8 hex>`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GenId(pub String);

/// One byte range of one immutable object, with the xxh3-64 its writer
/// recorded for exactly those bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlockRef {
    pub key: String,
    pub off: u64,
    pub len: u32,
    pub xxh3: u64,
}

/// One vector of one upserted document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VectorData {
    Dense(Vec<f32>),
    Sparse {
        indices: Vec<u32>,
        values: Vec<f32>,
    },
    /// Late-interaction tokens, one row per token.
    Multi(Vec<Vec<f32>>),
}

/// The API's filter JSON, stored verbatim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilterJson(pub serde_json::Value);

/// One mutation, as committed to a namespace's WAL.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    Upsert {
        id: String,
        vectors: Vec<(String, VectorData)>,
        payload: serde_json::Value,
    },
    Patch {
        id: String,
        set: serde_json::Map<String, serde_json::Value>,
        unset: Vec<String>,
    },
    Delete {
        id: String,
    },
    /// Applies to rows with seq below this op's seq.
    DeleteByFilter {
        filter: FilterJson,
    },
    DeleteNamespace,
}

/// A read or write that cannot be answered exactly. Never an empty result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: RefusalCode,
    pub what: String,
    pub retry_after_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RefusalCode {
    BlockMissing,
    DigestMismatch,
    StoreTimeout,
    Fenced,
    PositionNotReached,
    UnknownTag,
    /// A write that reached no put by its deadline (it waited behind earlier
    /// commits, or the LIST for its number did not answer), or a resolved
    /// write whose read before its put failed: nothing of it was stored, so
    /// it may be sent again.
    NotCommitted,
}

impl Refusal {
    pub fn new(code: RefusalCode, what: impl Into<String>) -> Self {
        Self {
            code,
            what: what.into(),
            retry_after_ms: None,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.what)
    }
}

impl std::error::Error for Refusal {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ops_round_trip_through_json() {
        let mut set = serde_json::Map::new();
        set.insert("brand".into(), serde_json::json!("acme"));
        let ops = vec![
            Op::Upsert {
                id: "d1".into(),
                vectors: vec![
                    ("embed".into(), VectorData::Dense(vec![0.5, -1.0])),
                    (
                        "sparse".into(),
                        VectorData::Sparse {
                            indices: vec![3, 9],
                            values: vec![0.25, 1.0],
                        },
                    ),
                    ("tok".into(), VectorData::Multi(vec![vec![1.0], vec![2.0]])),
                ],
                payload: serde_json::json!({"a": 1}),
            },
            Op::Patch {
                id: "d1".into(),
                set,
                unset: vec!["old".into()],
            },
            Op::Delete { id: "d2".into() },
            Op::DeleteByFilter {
                filter: FilterJson(serde_json::json!({"must": []})),
            },
            Op::DeleteNamespace,
        ];
        let bytes = serde_json::to_vec(&ops).unwrap();
        let back: Vec<Op> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back, ops);
    }
}

#[cfg(test)]
mod namespace_id_tests {
    use super::*;

    /// hostile ids are refused at construction, by every route an id
    /// enters (new, try_from, serde), so none can reach an object key.
    #[test]
    fn mdr1_b6_a_hostile_namespace_id_never_becomes_a_namespace_id() {
        let long = "a".repeat(NAMESPACE_ID_MAX_LEN + 1);
        let hostile = [
            "",
            "ns_a/../ns_b",
            "ns_a/",
            "/ns_a",
            "..",
            ".",
            "ns_a.b",
            "ns a",
            "ns_a\0",
            "ns_a\n",
            "ns_%2F",
            "ns_\u{00e9}",
            long.as_str(),
        ];
        for id in hostile {
            assert!(NamespaceId::new(id).is_err(), "new accepted {id:?}");
            assert!(
                NamespaceId::try_from(id.to_string()).is_err(),
                "try_from accepted {id:?}"
            );
            let json = serde_json::to_string(id).unwrap();
            assert!(
                serde_json::from_str::<NamespaceId>(&json).is_err(),
                "serde accepted {id:?}"
            );
        }
    }

    #[test]
    fn mdr1_b6_the_api_s_ids_and_existing_fixtures_stay_valid() {
        let max = "a".repeat(NAMESPACE_ID_MAX_LEN);
        for id in [
            "ns_4e062c9cb4",
            "ns_a",
            "n1",
            "ds",
            "p5_many_0001",
            "mxp-plane",
            max.as_str(),
        ] {
            let ns = NamespaceId::new(id).unwrap();
            assert_eq!(ns.as_str(), id);
            let back: NamespaceId =
                serde_json::from_str(&serde_json::to_string(&ns).unwrap()).unwrap();
            assert_eq!(back, ns, "serde round-trips {id:?}");
        }
    }

    #[test]
    #[should_panic(expected = "invalid namespace id")]
    fn mdr1_b6_of_panics_instead_of_holding_an_invalid_id() {
        let _ = NamespaceId::of("ns_a/ns_b");
    }
}

/// the body of a namespace's existence record
/// ([`crate::v2::keys::exists_record`]). Its presence is what counts; the
/// body names what created it, for an operator reading the bucket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistsRecord {
    pub format: u32,
    pub created_by: String,
}

impl ExistsRecord {
    pub fn new(created_by: &str) -> Self {
        Self {
            format: 1,
            created_by: created_by.to_string(),
        }
    }
}
