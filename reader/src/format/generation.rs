//! Generations and the sequenced commit chain, MSF-SPEC § 3 / the gen/ metadata move / the sequenced commit chain.
//!
//! THE SEQ IS IN THE NAME, which is what makes a PITR-anchored I5 possible
//! without opening a single object. A generation directory is
//! `g-<seq:020>-<boot>` and a chain entry is `<epoch:020>-<seq:020>.json`, so
//! the oldest capture frontier a dataset must be able to roll forward from is
//! readable from two listings.
//!
//! Both parsers are STRICT about field width for the same reason shard-rs is: a
//! short field parses to a valid number while breaking the property that
//! lexicographic order equals numeric order, so a loose parse would produce
//! names that sort wrong rather than names that are rejected.

/// The capture frontier a generation id encodes.
///
/// `None` means the name is not a generation id. Callers must treat that as
/// "cannot establish a floor" rather than as zero: a floor of zero reads as
/// "nothing to protect", which is the one wrong answer that would let a check
/// pass over a dataset it never examined.
pub fn generation_id_seq(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("g-")?;
    let (seq, boot) = rest.split_once('-')?;
    if boot.is_empty() || seq.len() != 20 || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

/// The capture frontier a chain entry's name encodes.
///
/// The epoch half is parsed and discarded here on purpose: resolving WHICH
/// entry is the head needs the epoch (readers order by epoch then seq), and
/// asking how far back the WAL must reach does not. The oldest seq in the chain
/// is the answer regardless of which owner wrote it.
pub fn chain_entry_seq(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".json")?;
    let (epoch, seq) = stem.split_once('-')?;
    if epoch.len() != 20 || seq.len() != 20 {
        return None;
    }
    if !epoch.bytes().all(|b| b.is_ascii_digit()) || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

/// The `(epoch, seq)` a chain entry's name encodes, which is what ORDERS the
/// chain.
///
/// [`chain_entry_seq`] discards the epoch on purpose because the replay floor
/// does not need it. Resolving WHICH entry is the head does: readers order by
/// epoch first, so a deposed writer's higher seq under a stale epoch loses.
/// Two functions rather than one so neither caller can accidentally use the
/// other's ordering.
pub fn chain_entry_coord(name: &str) -> Option<(u64, u64)> {
    let stem = name.strip_suffix(".json")?;
    let (epoch, seq) = stem.split_once('-')?;
    if epoch.len() != 20 || seq.len() != 20 {
        return None;
    }
    if !epoch.bytes().all(|b| b.is_ascii_digit()) || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((epoch.parse().ok()?, seq.parse().ok()?))
}

/// Which metadata root a validator should read.
///
/// The distinction exists because a dataset's metadata moved: the gen/ metadata move writes it
/// under `gen/<id>/` and the COMMIT chain names which one is live, while
/// `latest/` remains the BLOB root and, before the cutover, the metadata root
/// too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationRoot {
    /// No commit chain, so `latest/` holds the metadata. Every dataset written
    /// before the gen/ metadata move W2, which today is all of them.
    Latest,
    /// The chain's head resolves here.
    Generation {
        gen_id: String,
        epoch: u64,
        seq: u64,
    },
}

impl ValidationRoot {
    /// How the report NAMES what it validated. A finding that says an artifact
    /// is absent is only actionable next to the root it looked in.
    pub fn label(&self) -> String {
        match self {
            ValidationRoot::Latest => "latest/".to_string(),
            ValidationRoot::Generation { gen_id, epoch, seq } => {
                format!("gen/{gen_id} (chain head epoch {epoch}, seq {seq})")
            }
        }
    }
}

/// The generation a commit entry names.
///
/// A chain entry that parses as JSON without a `generation` is a REFUSAL rather
/// than a fallback: it named something and the name could not be read, which is
/// different from there being no chain at all.
pub fn commit_generation(bytes: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    v.get("generation")
        .and_then(|g| g.as_str())
        .filter(|g| !g.is_empty())
        .map(|g| g.to_string())
}

/// What a dataset's generations say about how far back the WAL must reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayFloor {
    /// No generations, so nothing constrains replay beyond `last_compacted_seq`.
    /// This is every dataset written before the gen/ metadata move W1.
    Absent,
    /// The oldest generation captures at this seq; PITR must be able to restore
    /// it and roll forward, so the WAL has to cover from here.
    Oldest(u64),
    /// Something under the generation prefixes could not be read as a
    /// generation or a chain entry. Not a floor and not an absence: reporting
    /// either would answer a question this reader could not ask.
    Unreadable,
}
