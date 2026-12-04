//! `mvs explain` — the restore plan, and the refusal that stops an unsound one.
//!
//! MVS-PITR-DESIGN §6. The plan is READ-ONLY and it is the whole point: an
//! operator gets to see what a restore would do, and what it would be worth,
//! before anything writes. Requirement 24.
//!
//! WHY A PLAN CAN BE UNSOUND WHILE EVERY EXISTING CHECK PASSES. `fsck` asks
//! whether the DATASET is well formed. A plan asks whether a PARTICULAR RANGE of
//! it can be replayed, and those differ: a WAL hole below the plan's floor is
//! irrelevant to this restore and a hole inside its span makes the restore
//! impossible, while both look identical to a whole-tree check. So I5 and I10
//! are re-evaluated here over exactly the plan's range rather than inherited
//! from the fsck report.
//!
//! REFUSAL IS THE DELIVERABLE, not an error path. A plan that cannot be executed
//! must say which invariant it violates, because "restore failed" three hours
//! into a replay is the outcome this verb exists to prevent.

use crate::format::{generation::ReplayFloor, guarantees, guarantees::TimestampRegime};
use crate::fsck;
use crate::prefix::Dataset;
use anyhow::Result;
use serde::Serialize;

/// What the operator asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetSpec {
    /// Restore to the state immediately BEFORE this seq was applied.
    BeforeSeq(u64),
    /// Restore to the state immediately AFTER this seq was applied.
    AfterSeq(u64),
    /// Restore to a wall-clock instant.
    At(String),
}

/// How the target seq was arrived at. The distinction is the single most
/// important line of the output: it separates "the state at that instant" from
/// "the state at some instant inside a window".
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Resolution {
    /// The caller named a seq, so there is nothing to resolve and no window.
    ExplicitSeq { seq: u64 },
    /// A timestamp target inside the exact regime. NOT YET IMPLEMENTED here,
    /// and it refuses rather than approximating: resolving `--at T` exactly
    /// means reading each entry's `occurred_at`, and this crate reads WAL
    /// object NAMES rather than entry bytes by deliberate design (that
    /// independence is what makes it a second opinion on the format). Returning
    /// a segment-granular answer under the "exact" label would be the one wrong
    /// answer this whole area exists to prevent.
    TimestampExactUnavailable { frontier_from_seq: u64 },
    /// A timestamp target below the frontier. There is no exact answer to give,
    /// and saying so is the correct output rather than a failure.
    TimestampLegacyApproximate { frontier: Option<u64> },
}

/// One reason the plan cannot be executed, naming the invariant it breaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Refusal {
    /// `I5`, `I10`, or `PLAN` for a target that is not reachable at all.
    pub invariant: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct WalCoverage {
    /// The span the replay must read, inclusive.
    pub from_seq: u64,
    pub to_seq: u64,
    /// Segments whose ranges intersect the span.
    pub segments: Vec<u64>,
    /// Seq ranges inside the span that no shipped segment covers.
    pub holes: Vec<(u64, u64)>,
    /// False when sidecars are missing and readiness has not been stamped, so
    /// the interior could not be measured. Reported rather than folded into
    /// `holes`, because unmeasured and empty are different answers.
    pub interior_measured: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlannedArtifact {
    pub key: String,
    pub source: &'static str,
    pub present: bool,
    pub hash_ok: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RestorePlan {
    pub namespace_id: String,
    pub shard_id: String,
    /// The metadata root the plan was built from, named for the same reason
    /// fsck names it: an absent artifact and a wrong prefix look identical.
    pub validated_root: String,
    pub target_seq: Option<u64>,
    pub resolution: Resolution,
    pub regime: TimestampRegime,
    /// The tiers that hold AT THE TARGET, in §4.3's order. Empty is a real
    /// answer for old history and is printed as such.
    pub tiers: Vec<&'static str>,
    pub base_generation: Option<String>,
    pub replay_floor: Option<u64>,
    pub highwater: Option<u64>,
    pub wal: Option<WalCoverage>,
    pub artifacts: Vec<PlannedArtifact>,
    pub destination_lineage: Option<String>,
    pub refusals: Vec<Refusal>,
}

impl RestorePlan {
    pub fn is_sound(&self) -> bool {
        self.refusals.is_empty()
    }
}

/// Build the plan. Reads only; writes nothing, ever.
pub async fn build(ds: &Dataset, spec: &TargetSpec) -> Result<RestorePlan> {
    let l = fsck::load(ds).await?;
    let g = match ds
        .get_if_present(&format!(
            "{}/{}",
            ds.shard_prefix(),
            guarantees::OBJECT_NAME
        ))
        .await?
    {
        Some(bytes) => guarantees::parse(&bytes)?,
        // ABSENT IS NOT A FAILURE. A shard written before the frontier object
        // existed has no recorded guarantee, and the correct plan says every
        // tier is legacy rather than refusing to plan at all.
        None => guarantees::HistoryGuarantees::default(),
    };
    Ok(assemble(ds, &l, &g, spec))
}

/// The pure half, so every branch is testable without a store.
pub(crate) fn assemble(
    ds: &Dataset,
    l: &fsck::Loaded,
    g: &guarantees::HistoryGuarantees,
    spec: &TargetSpec,
) -> RestorePlan {
    let mut refusals = Vec::new();

    let (target_seq, resolution) = match spec {
        TargetSpec::BeforeSeq(s) => (
            Some(s.saturating_sub(1)),
            Resolution::ExplicitSeq { seq: *s },
        ),
        TargetSpec::AfterSeq(s) => (Some(*s), Resolution::ExplicitSeq { seq: *s }),
        TargetSpec::At(_) => {
            // Without a target seq there is no span, so the regime is reported
            // against the HIGHWATER: it answers "could a timestamp target here
            // even be exact", which is what an operator needs before choosing.
            let probe = l.highwater.unwrap_or(0);
            match g.regime_at(probe) {
                TimestampRegime::Exact { from_seq } => {
                    refusals.push(Refusal {
                        invariant: "PLAN",
                        detail: format!(
                            "a timestamp target at or above seq {from_seq} resolves EXACTLY \
                             from each entry's occurred_at, and this reader reads WAL object \
                             names rather than entry bytes by design. Refusing rather than \
                             returning a segment-granular answer under an exact label. Use \
                             --after-seq / --before-seq, or resolve the timestamp with the \
                             shard"
                        ),
                    });
                    (
                        None,
                        Resolution::TimestampExactUnavailable {
                            frontier_from_seq: from_seq,
                        },
                    )
                }
                TimestampRegime::LegacyApproximate { frontier } => {
                    refusals.push(Refusal {
                        invariant: "PLAN",
                        detail: match frontier {
                            Some(f) => format!(
                                "no exact timestamp resolution exists below seq {f}: entries \
                                 there carry no occurred_at, so the best available answer is \
                                 the segment uploaded around then and its window is the \
                                 segment cadence. Name a seq instead"
                            ),
                            None => "no timestamp frontier is recorded for this shard, so no \
                                     entry is known to carry occurred_at and a timestamp \
                                     target cannot be resolved at all. Name a seq instead"
                                .to_string(),
                        },
                    });
                    (None, Resolution::TimestampLegacyApproximate { frontier })
                }
            }
        }
    };

    let regime = g.regime_at(target_seq.unwrap_or_else(|| l.highwater.unwrap_or(0)));
    let tiers = target_seq.map(|s| g.tiers_at(s)).unwrap_or_default();

    let replay_floor = match l.replay_floor {
        ReplayFloor::Oldest(s) => Some(s),
        ReplayFloor::Absent => None,
        ReplayFloor::Unreadable => {
            refusals.push(Refusal {
                invariant: "PLAN",
                detail: "the generation prefix holds something this reader could not parse, \
                         so the replay floor is unknown. An unknown floor is not an absent \
                         one: planning against it would pick a base generation that may not \
                         be the oldest retained"
                    .into(),
            });
            None
        }
    };

    // I5 OVER EXACTLY THE PLAN'S RANGE, which is the difference between this and
    // the fsck report. A hole below the floor does not touch this restore.
    // THE REPLAY FLOOR IS NOT SEQ 1, and getting this wrong makes every plan on
    // a healthy shard refuse. The snapshot already holds every write through
    // `last_compacted_seq`, so replay starts ABOVE it; the WAL is not expected
    // to reach back further and gc_wal_segments actively deletes what does.
    //
    // A generation floor, when there is one, is the STRONGER constraint: PITR
    // must be able to restore the oldest retained generation and roll forward
    // from ITS version, which can be below this snapshot's frontier. So the plan
    // floor is the lower of the two when both exist.
    let compacted_floor = l.meta.as_ref().map(|m| m.last_compacted_seq());
    let plan_floor = match (replay_floor, compacted_floor) {
        (Some(g), Some(c)) => g.min(c.saturating_add(1)),
        (Some(g), None) => g,
        (None, Some(c)) => c.saturating_add(1),
        // No generations and no meta. Refusing to guess a floor is right: a
        // guess of 1 demands WAL that was legitimately collected, and a guess of
        // the target demands none at all.
        (None, None) => {
            refusals.push(Refusal {
                invariant: "PLAN",
                detail: "no generation floor and no meta.json, so the replay floor is \
                         unknown. Every choice here is a guess that changes which WAL \
                         the plan demands, so none is made"
                    .into(),
            });
            0
        }
    };

    // A TARGET BELOW THE FLOOR IS THE AGED-OUT CASE, AND IT MUST REFUSE.
    //
    // Measured 2026-09-04, on this crate's own output: `explain --after-seq 5` against
    // a tree whose floor is 101 printed `replay span 101..=5 over 0 segment(s)`,
    // `I5 interior covered`, and `plan is SOUND`. The span is INVERTED, so it holds no
    // seqs, so the coverage walk finds no holes, so every check passes over a range
    // that does not exist. Silent, stable, and confidently wrong about the one thing
    // an operator asked.
    //
    // This is the shape MVS-PITR-DESIGN's anchor-ageing rule predicts: a stamped
    // (history_id, seq) is resolvable only while retention holds its window, and
    // platform-snapshot retention can outlive the PITR window. So the day a snapshot's
    // window expires, its anchor stops being restorable with NOTHING ELSE CHANGING,
    // and a planner that reports SOUND there promises exactness it cannot deliver.
    if let Some(t) = target_seq {
        if plan_floor > 0 && t < plan_floor {
            refusals.push(Refusal {
                invariant: "PLAN",
                detail: format!(
                    "target seq {t} is BELOW the replay floor {plan_floor}, so the WAL that \
                     would reach it was collected once its state folded into a snapshot. \
                     The moment asked for is outside the recoverable window [{plan_floor}, \
                     {}] and no tooling gets it back. If this target came from a stamped \
                     anchor, the anchor has AGED OUT: it was resolvable when it was \
                     written and the window has since moved past it",
                    l.highwater
                        .map(|h| h.to_string())
                        .unwrap_or_else(|| "unknown".into())
                ),
            });
        }
    }

    let wal = target_seq
        .filter(|_| plan_floor > 0)
        // An inverted span is not an empty one to walk. Filtering it out here as well
        // as refusing above keeps the WalCoverage that gets SERIALIZED from claiming
        // `covered` over a range with no seqs in it.
        .filter(|t| *t >= plan_floor)
        .map(|t| {
            let from = plan_floor;
            let cov = coverage(&l.wal_segments, &l.wal_sidecars, l.abutment_ready, from, t);
            for (a, b) in &cov.holes {
                refusals.push(Refusal {
                    invariant: "I5",
                    detail: format!(
                        "shipped WAL does not cover seqs {a}..={b}, which lie inside this plan's \
                     replay span {from}..={t}. The entries are in no object, so the replay \
                     cannot produce the target state"
                    ),
                });
            }
            if !cov.interior_measured {
                refusals.push(Refusal {
                    invariant: "I5",
                    detail: format!(
                        "interior coverage of the replay span {from}..={t} could not be measured: \
                     segments carry no .abut sidecars and abutment.ready is not stamped, so a \
                     segment before a hole is indistinguishable from one that spans it. \
                     Refusing rather than reporting an unmeasured span as covered"
                    ),
                });
            }
            cov
        });

    if let (Some(t), Some(hw)) = (target_seq, l.highwater) {
        if t > hw {
            refusals.push(Refusal {
                invariant: "PLAN",
                detail: format!(
                    "target seq {t} is above the shipped highwater {hw}. The state asked for \
                     has not reached object storage, so no restore can reproduce it"
                ),
            });
        }
    }

    // I10 OVER THE PLAN. Every artifact the base generation references must be
    // present, and a recorded hash must verify.
    let mut artifacts = Vec::new();
    for a in &l.referenced {
        if !a.present {
            refusals.push(Refusal {
                invariant: "I10",
                detail: format!(
                    "artifact {} referenced by {} is absent, so the restored generation \
                     would be missing data it claims to hold",
                    a.key, a.source
                ),
            });
        } else if a.hash_ok == Some(false) {
            refusals.push(Refusal {
                invariant: "I10",
                detail: format!(
                    "artifact {} referenced by {} is present but its content hash does not \
                     match the reference. Restoring it would silently install different bytes \
                     from the ones the generation was built on",
                    a.key, a.source
                ),
            });
        }
        artifacts.push(PlannedArtifact {
            key: a.key.clone(),
            source: a.source,
            present: a.present,
            hash_ok: a.hash_ok,
        });
    }

    RestorePlan {
        namespace_id: ds.namespace_id.clone(),
        shard_id: ds.shard_id.clone(),
        validated_root: format!("{:?}", l.root),
        target_seq,
        resolution,
        regime,
        tiers,
        base_generation: match &l.root {
            crate::format::generation::ValidationRoot::Generation { gen_id, .. } => {
                Some(gen_id.clone())
            }
            crate::format::generation::ValidationRoot::Latest => None,
        },
        replay_floor,
        highwater: l.highwater,
        wal,
        artifacts,
        destination_lineage: l.owner_lineage.as_ref().and_then(|o| o.history_id.clone()),
        refusals,
    }
}

/// Which segments cover `from..=to`, and what is missing.
///
/// SIDECARS ARE THE ONLY WAY TO SEE AN INTERIOR HOLE. A sealed segment is named
/// `{from_seq:010}.wal` and carries no `to_seq`, so from names alone a segment
/// before a hole simply appears to span it. `.abut` sidecars (MSF-SPEC 3.5.1)
/// carry the pair, and `abutment.ready` is what decides whether an un-sidecared
/// segment is backfill backlog or a measurement failure.
pub fn coverage(
    segments: &[u64],
    sidecars: &std::collections::BTreeMap<u64, u64>,
    abutment_ready: bool,
    from: u64,
    to: u64,
) -> WalCoverage {
    let mut in_span: Vec<u64> = Vec::new();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut unmeasured = false;
    let mut sorted: Vec<u64> = segments.to_vec();
    sorted.sort_unstable();
    for (i, s) in sorted.iter().enumerate() {
        let end = match sidecars.get(s) {
            Some(e) => *e,
            None => {
                // No sidecar. Fall back to the next segment's start minus one,
                // which is the span inference inference, and REMEMBER that this span
                // was inferred rather than read.
                unmeasured = true;
                match sorted.get(i + 1) {
                    Some(next) => next.saturating_sub(1),
                    None => to.max(*s),
                }
            }
        };
        if end >= from && *s <= to {
            in_span.push(*s);
            ranges.push((*s, end));
        }
    }
    ranges.sort_unstable();
    let mut holes = Vec::new();
    let mut cursor = from;
    for (a, b) in &ranges {
        if *a > cursor {
            holes.push((cursor, a - 1));
        }
        cursor = cursor.max(b.saturating_add(1));
    }
    if cursor <= to {
        holes.push((cursor, to));
    }
    WalCoverage {
        from_seq: from,
        to_seq: to,
        segments: in_span,
        holes,
        // Only an un-sidecared segment that the plan actually READ makes the
        // interior unmeasured, and only once readiness says every segment
        // should have one. Before readiness the backfill is still running and
        // an inferred span is the best available answer, not a defect.
        interior_measured: !(unmeasured && abutment_ready),
    }
}

/// Render for a human. JSON is the other mode and is the serialized plan.
pub fn render(p: &RestorePlan) -> String {
    let mut o = String::new();
    o.push_str(&format!("plan for {}/{}\n", p.namespace_id, p.shard_id));
    o.push_str(&format!("  read at            {}\n", p.validated_root));
    o.push_str(&format!(
        "  target seq         {}\n",
        p.target_seq
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unresolved".into())
    ));
    o.push_str(&format!(
        "  resolution         {}\n",
        describe(&p.resolution)
    ));
    o.push_str(&format!(
        "  guarantee tiers    {}\n",
        if p.tiers.is_empty() {
            "none (legacy on every axis)".to_string()
        } else {
            p.tiers.join(", ")
        }
    ));
    o.push_str(&format!(
        "  base generation    {}\n",
        p.base_generation
            .clone()
            .unwrap_or_else(|| "latest/ (no commit chain)".into())
    ));
    o.push_str(&format!(
        "  replay floor       {}\n",
        p.replay_floor
            .map(|s| s.to_string())
            .unwrap_or_else(|| "none (no generations)".into())
    ));
    o.push_str(&format!(
        "  shipped highwater  {}\n",
        p.highwater
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".into())
    ));
    if let Some(w) = &p.wal {
        o.push_str(&format!(
            "  replay span        {}..={} over {} segment(s)\n",
            w.from_seq,
            w.to_seq,
            w.segments.len()
        ));
        o.push_str(&format!(
            "  I5 interior        {}\n",
            if !w.interior_measured {
                "COULD NOT MEASURE".to_string()
            } else if w.holes.is_empty() {
                "covered".to_string()
            } else {
                format!("{} hole(s)", w.holes.len())
            }
        ));
    }
    o.push_str(&format!(
        "  I10 artifacts      {} referenced, {} present, {} hash-verified\n",
        p.artifacts.len(),
        p.artifacts.iter().filter(|a| a.present).count(),
        p.artifacts
            .iter()
            .filter(|a| a.hash_ok == Some(true))
            .count()
    ));
    o.push_str(&format!(
        "  destination        {}\n",
        p.destination_lineage
            .clone()
            .unwrap_or_else(|| "no lineage published".into())
    ));
    if p.refusals.is_empty() {
        o.push_str("\nplan is SOUND\n");
    } else {
        o.push_str(&format!(
            "\nplan REFUSED, {} reason(s):\n",
            p.refusals.len()
        ));
        for r in &p.refusals {
            o.push_str(&format!("  {:<5} {}\n", r.invariant, r.detail));
        }
    }
    o
}

fn describe(r: &Resolution) -> String {
    match r {
        Resolution::ExplicitSeq { seq } => format!("explicit seq {seq}, no window"),
        Resolution::TimestampExactUnavailable { frontier_from_seq } => format!(
            "exact regime from seq {frontier_from_seq}, but this reader cannot resolve a \
             timestamp"
        ),
        Resolution::TimestampLegacyApproximate { frontier: Some(f) } => {
            format!("legacy-approximate, window is the segment cadence (exact only from seq {f})")
        }
        Resolution::TimestampLegacyApproximate { frontier: None } => {
            "legacy-approximate, no exact-timestamp frontier recorded".into()
        }
    }
}
