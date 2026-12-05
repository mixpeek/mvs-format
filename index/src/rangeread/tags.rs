//! Per-field layout tags: every vector field's header says
//! which technique and version wrote it, so a later switch of technique reads
//! what is on disk and rebuilds only the fields whose tags differ, with no
//! migration step.
//!
//! One map per field, string keys to string values, in each field's
//! range-read head and mirrored in the generation's `meta.json` as
//! `field_tags`. Every reader validates it against [`KNOWN`] and refuses a key
//! or value it does not know with [`UnknownLayoutTag`], naming the field, so a
//! header written by a newer technique is never read as an older one.
//!
//! The multi-vector fields of the range-read layout register their keys (candidates,
//! token pooling, token storage) in the same table.

use std::collections::BTreeMap;
use std::fmt;

/// Every tag key this build reads, with the values it accepts. A key in
/// [`NUMERIC`] accepts any decimal integer instead.
pub const KNOWN: &[(&str, &[&str])] = &[
    ("layout", &["range_read"]),
    ("layout_version", &["1"]),
    // RaBitQ 1-bit sign codes over the padded power-of-two rotation, or
    // dimension-exact codes of the residual to the int8 centroid with the
    // per-vector correction (`rangeread::packed`).
    ("codes", &["rabitq1", "rabitq1pr", "rq4"]),
    // Rerank rows: f16 vector, then the row's id.
    ("rerank", &["f16"]),
    // Head centroids: 4-bit or int8, per-centroid scale.
    ("centroids", &["q4", "i8"]),
    // How the head holds its clusters: all in the head (version 2 to 4), or a
    // coarse level in the head and fixed-length fine rows beside it (version
    // 5). Not a shaping tag: the cluster objects are the same either way.
    ("head", &["one_level", "two_level"]),
    // Attribute postings rows (4.30): 4-bit scalar quantisation.
    ("attr", &["sq4"]),
    // Multi-vector fields (4.36): the candidate generator, the token rerank
    // storage (int8 with a per-token f32 scale) and token pooling.
    ("candidates", &["plaid", "muvera"]),
    ("tokens", &["int8"]),
    ("token_pooling", &["off", "2", "3"]),
    // Which encoder family wrote the field: text and
    // visual multi-vector fields choose their generator and pooling apart.
    ("modality", &["text", "visual"]),
];

/// Tag keys whose value is a decimal integer.
pub const NUMERIC: &[&str] = &[
    "cluster_size",
    "candidates_version",
    "plaid_centroids",
    "plaid_coarse",
    // The longest document in a multi-vector layout, in tokens: the reader's
    // per-document reserve under its byte bound. Describes the data, not the
    // object format, so it is not a shaping tag.
    "max_doc_tokens",
];

/// Keys only a dense field carries, and keys only a multi-vector field
/// carries. A field holding one of each is refused: no technique writes both.
pub const DENSE_ONLY: &[&str] = &["codes", "rerank", "attr", "head"];
pub const MULTI_VECTOR_ONLY: &[&str] = &[
    "modality",
    "candidates",
    "candidates_version",
    "tokens",
    "token_pooling",
    "plaid_centroids",
    "plaid_coarse",
    "max_doc_tokens",
];

/// Tags that decide the bytes of a field's objects. A previous generation's
/// object is reused only when all of these are equal (a key a field does not
/// carry compares equal to its absence).
pub const SHAPING: &[&str] = &[
    "codes",
    "rerank",
    "centroids",
    "cluster_size",
    "attr",
    "candidates",
    "candidates_version",
    "tokens",
    "token_pooling",
    "plaid_centroids",
    "plaid_coarse",
];

/// A tag this build does not know, on a named field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownLayoutTag {
    pub field: String,
    pub key: String,
    pub value: String,
}

impl fmt::Display for UnknownLayoutTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown layout tag {}={} on field {}: written by a technique this build \
             does not read; refusing rather than reading it as another",
            self.key, self.value, self.field
        )
    }
}

impl std::error::Error for UnknownLayoutTag {}

/// One vector field's tags.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldTags(pub BTreeMap<String, String>);

impl FieldTags {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn insert(&mut self, key: &str, value: impl Into<String>) {
        self.0.insert(key.to_string(), value.into());
    }

    /// The tags this build writes for a dense range-read field.
    pub fn current(cluster_size: usize, centroid_bits: u32) -> Self {
        let mut t = Self::default();
        t.insert("layout", "range_read");
        t.insert("layout_version", "1");
        t.insert("codes", "rabitq1");
        t.insert("rerank", "f16");
        t.insert("centroids", if centroid_bits == 4 { "q4" } else { "i8" });
        t.insert("cluster_size", cluster_size.to_string());
        t.insert("attr", "sq4");
        t
    }

    /// The tags this build writes for a dense field of `dim` dimensions: the
    /// defaults with its codes ([`super::codes_for`]).
    pub fn current_for(dim: usize) -> Self {
        let mut t = Self::current(super::build::RR_CLUSTER_TARGET, super::CENTROID_BITS);
        t.insert("codes", super::codes_for(dim).tag());
        t
    }

    /// The tags this build writes for a multi-vector (late interaction) field,
    /// the range-read layout as decided by measurement on 2026-10-14
    ///
    /// PLAID-style token centroids, int8 tokens with a per-token scale, and
    /// no token pooling (only factor 1 held recall@10 0.95 against exact
    /// MaxSim). `coarse` is 0 for a single-level centroid table.
    pub fn multi_vector(plaid_centroids: usize, coarse: usize) -> Self {
        Self::multi_vector_for("text", "plaid", "off", plaid_centroids, coarse)
    }

    /// A multi-vector field's tags with its modality, generator and pooling
    /// named. Text and visual fields are separate fields with their own tags,
    /// so the visual measurement sets its own
    /// generator and pooling without touching text's.
    pub fn multi_vector_for(
        modality: &str,
        candidates: &str,
        token_pooling: &str,
        plaid_centroids: usize,
        coarse: usize,
    ) -> Self {
        let mut t = Self::default();
        t.insert("layout", "range_read");
        t.insert("layout_version", "1");
        t.insert("modality", modality);
        t.insert("candidates", candidates);
        t.insert("candidates_version", "1");
        t.insert("tokens", "int8");
        t.insert("token_pooling", token_pooling);
        t.insert("plaid_centroids", plaid_centroids.to_string());
        t.insert("plaid_coarse", coarse.to_string());
        t
    }

    /// What a head written before tags existed holds: version 2 heads were
    /// int8 centroids at 1,000-row clusters, version 3 heads 4-bit centroids
    /// at 400.
    pub fn v1_defaults(head_version: u32) -> Self {
        if head_version <= 2 {
            Self::current(1_000, 8)
        } else {
            Self::current(400, 4)
        }
    }

    /// Refuse any key or value this build does not know.
    pub fn validate(&self, field: &str) -> Result<(), UnknownLayoutTag> {
        for (k, v) in &self.0 {
            let ok = if NUMERIC.contains(&k.as_str()) {
                v.parse::<u64>().is_ok()
            } else {
                KNOWN
                    .iter()
                    .find(|(key, _)| key == k)
                    .is_some_and(|(_, values)| values.contains(&v.as_str()))
            };
            if !ok {
                return Err(UnknownLayoutTag {
                    field: field.to_string(),
                    key: k.clone(),
                    value: v.clone(),
                });
            }
        }
        // A key of the other kind of field is as unknown here as a key no
        // technique writes.
        let has = |keys: &'static [&'static str]| -> Option<&'static str> {
            keys.iter().find(|k| self.0.contains_key(**k)).copied()
        };
        if let (Some(_), Some(mv)) = (has(DENSE_ONLY), has(MULTI_VECTOR_ONLY)) {
            return Err(UnknownLayoutTag {
                field: field.to_string(),
                key: mv.to_string(),
                value: self.0[mv].clone(),
            });
        }
        Ok(())
    }

    /// Do two fields' objects have the same bytes shape?
    pub fn same_shape(&self, other: &Self) -> bool {
        SHAPING.iter().all(|k| self.get(k) == other.get(k))
    }
}

#[cfg(test)]
mod multi_vector_tests {
    use super::*;

    #[test]
    fn multi_vector_tags_validate_and_shape_by_technique() {
        let t = FieldTags::multi_vector(65_536, 0);
        t.validate("colbert")
            .expect("this build reads its own multi-vector tags");
        assert_eq!(t.get("candidates"), Some("plaid"));
        assert_eq!(t.get("token_pooling"), Some("off"));
        // A different centroid count or pooling factor is a different shape.
        assert!(!t.same_shape(&FieldTags::multi_vector(16_384, 0)));
        let mut pooled = t.clone();
        pooled.insert("token_pooling", "2");
        assert!(!t.same_shape(&pooled));
        assert!(t.same_shape(&FieldTags::multi_vector(65_536, 0)));
    }

    #[test]
    fn text_and_visual_fields_carry_their_own_technique() {
        let text = FieldTags::multi_vector(65_536, 1_024);
        let visual = FieldTags::multi_vector_for("visual", "muvera", "2", 65_536, 1_024);
        text.validate("colbert").unwrap();
        visual.validate("colqwen").unwrap();
        assert_eq!(text.get("modality"), Some("text"));
        assert_eq!(visual.get("candidates"), Some("muvera"));
        assert!(!text.same_shape(&visual));
        let mut odd = text.clone();
        odd.insert("modality", "audio");
        assert!(odd.validate("clap").is_err());
    }

    #[test]
    fn an_unknown_multi_vector_technique_is_refused_by_name() {
        let mut t = FieldTags::multi_vector(65_536, 256);
        t.insert("candidates", "warp");
        let err = t.validate("colbert").unwrap_err();
        assert_eq!(
            (err.key.as_str(), err.value.as_str()),
            ("candidates", "warp")
        );
        assert!(err.to_string().contains("on field colbert"));
        // A multi-vector field never carries dense keys.
        let mut mixed = FieldTags::multi_vector(65_536, 0);
        mixed.insert("codes", "rabitq1");
        assert!(mixed.validate("colbert").is_err());
    }
}
