//! `mvs` — the standalone MSF reader, validator and inspector.
//!
//! Exit codes are three-valued on purpose (see `msf_read::exit`): clean,
//! findings, and instrument failure are different answers and a validator that
//! cannot say the third reports its own blindness as a verdict.

use anyhow::Result;
use clap::{Parser, Subcommand};
use msf_read::{exit, fsck, history, homes, inspect, plan, prefix::Dataset, snapshots, v2};

#[derive(Parser)]
#[command(
    name = "mvs",
    about = "Read, validate and inspect a .mvs prefix without the shard"
)]
struct Cli {
    /// Local directory containing `snapshots/`, or omit and pass --bucket or --s3-bucket.
    #[arg(long, global = true)]
    root: Option<String>,
    /// GCS bucket holding the tree.
    #[arg(long, global = true)]
    bucket: Option<String>,
    /// S3 bucket holding the tree (AWS, or any S3-compatible store named by AWS_ENDPOINT_URL).
    #[arg(long, global = true)]
    s3_bucket: Option<String>,
    /// Tree root inside the bucket. Every deployed plane writes `mvs`.
    #[arg(long, global = true, default_value = "mvs")]
    store_prefix: String,
    #[arg(long, global = true, default_value = "default")]
    namespace: String,
    #[arg(long, global = true, default_value = "s0")]
    shard: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate MSF-SPEC invariants I1 through I8.
    Fsck {
        /// Leader-lease TTL for I8.
        #[arg(long, default_value_t = msf_read::format::wal::DEFAULT_LEADER_TTL_SECS)]
        leader_ttl_secs: u64,
        #[arg(long)]
        json: bool,
        /// Treat any could_not_measure verdict as a finding. For a nightly that
        /// wants to know the moment a check stops being able to conclude.
        #[arg(long)]
        strict: bool,
    },
    /// Invariant I15 (single home) one index at a time, a JSON line per index.
    /// Bounded memory where `fsck` holds every blob, so it runs against a
    /// shared dataset. Exit 1 when any index fails.
    Homes {
        /// Only this index.
        #[arg(long)]
        index: Option<String>,
        /// Blob reads in flight per index.
        #[arg(long, default_value_t = 16)]
        concurrency: usize,
        /// Indexes read at once.
        #[arg(long, default_value_t = 8)]
        index_concurrency: usize,
    },
    /// MVS v2: invariant I19 of namespace --namespace (the WAL's running
    /// setsum against every chain entry), from the stored bytes. --root is the
    /// store's tree root (the directory holding `ns/`).
    V2Fsck {
        #[arg(long)]
        json: bool,
        /// Treat a chain step whose commits are no longer retained as a finding.
        #[arg(long)]
        strict: bool,
    },
    /// Print the metadata tree as JSON.
    Inspect,
    /// Dump index rows as JSONL.
    Dump {
        #[arg(long)]
        index: String,
    },
    /// The audit trail from SHIPPED WAL: the CDC surface and the history reader
    /// are the same code.
    History {
        #[arg(long)]
        from_seq: Option<u64>,
        #[arg(long)]
        to_seq: Option<u64>,
        /// Only entries naming this point. Filter-scoped and control-plane ops
        /// name none, so they never match.
        #[arg(long)]
        point: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the generations the COMMIT CHAIN names, and any written but never
    /// published.
    Snapshots {
        #[arg(long)]
        json: bool,
    },
    /// Print what a restore to a target would do, and refuse an unsound plan.
    ///
    /// READ-ONLY. It writes nothing, which is the point: an operator sees the
    /// span, the guarantee tier and the invariant violations BEFORE anything
    /// runs, rather than three hours into a replay.
    Explain {
        /// Restore to the state immediately BEFORE this seq was applied.
        #[arg(long, conflicts_with_all = ["after_seq", "at"])]
        before_seq: Option<u64>,
        /// Restore to the state immediately AFTER this seq was applied.
        #[arg(long, conflicts_with_all = ["before_seq", "at"])]
        after_seq: Option<u64>,
        /// Restore to a wall-clock instant.
        #[arg(long, conflicts_with_all = ["before_seq", "after_seq"])]
        at: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

fn open(cli: &Cli) -> Result<Dataset> {
    match (&cli.root, &cli.bucket, &cli.s3_bucket) {
        (Some(root), None, None) => Dataset::local(root, &cli.namespace, &cli.shard),
        (None, Some(bucket), None) => Dataset::gcs(bucket, &cli.store_prefix, &cli.namespace, &cli.shard),
        (None, None, Some(bucket)) => Dataset::s3(bucket, &cli.store_prefix, &cli.namespace, &cli.shard),
        _ => anyhow::bail!("pass exactly one of --root (local), --bucket (GCS) or --s3-bucket (S3)"),
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let code = match run(&cli).await {
        Ok(code) => code,
        Err(e) => {
            // An error here is the INSTRUMENT failing, not a verdict about the
            // data. Reporting it as findings would tell an operator their
            // dataset is broken when what broke is this tool's ability to look.
            eprintln!("mvs: could not complete the check: {e:#}");
            exit::INSTRUMENT_FAILURE
        }
    };
    std::process::exit(code);
}

async fn run(cli: &Cli) -> Result<i32> {
    let ds = open(cli)?;
    match &cli.cmd {
        Cmd::Homes {
            index,
            concurrency,
            index_concurrency,
        } => {
            let (n, failing, unmeasured) = homes::scan(
                ds,
                index.as_deref(),
                *concurrency,
                *index_concurrency,
                |r| println!("{}", serde_json::to_string(r).unwrap_or_default()),
            )
            .await?;
            if n == 0 {
                anyhow::bail!(
                    "no indexes found under the live metadata root; the target is wrong or empty"
                );
            }
            eprintln!(
                "homes: {n} index(es), {failing} failing, {unmeasured} could not be measured"
            );
            return Ok(if failing > 0 {
                exit::FINDINGS
            } else {
                exit::CLEAN
            });
        }
        Cmd::Fsck {
            leader_ttl_secs,
            json,
            strict,
        } => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let report = fsck::run(&ds, now, *leader_ttl_secs).await?;
            // An empty prefix is not a clean one. Every check returns
            // could_not_measure for want of an input, nothing fails, and the
            // report would read as healthy. Wrong bucket, wrong namespace and
            // wrong shard all land here, and they are the three easiest things
            // to get wrong on the command line.
            if !report.found_a_dataset() {
                anyhow::bail!(
                    "no .mvs objects found under namespace {:?} shard {:?} — the prefix is \
                     empty or the target is wrong. Refusing to report a clean bill of health \
                     for a dataset that is not there",
                    ds.namespace_id,
                    ds.shard_id
                );
            }
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                // WHERE, before WHAT. Every artifact-absent finding
                // below is only actionable next to the root that was read, and
                // "no meta.json" reads as a missing artifact whether the
                // artifact is missing or the validator looked in the wrong
                // prefix.
                println!("validated at {}\n", report.validated_root);
                for f in &report.findings {
                    println!(
                        "{:<3} {:<17} {}",
                        f.invariant,
                        format!("{:?}", f.verdict),
                        f.detail
                    );
                }
                println!(
                    "\n{} checked, {} failed, {} could not be measured",
                    report.findings.len(),
                    report.failed(),
                    report.unmeasured()
                );
            }
            // EXIT SEMANTICS, and the reason unmeasured does not force a 2.
            //
            // Some invariants CANNOT conclude on a well-formed v1 tree, by the
            // format's own admission: I5's interior needs a WAL entry encoding
            // MSF-SPEC section 7 leaves unpinned, and I10's integrity half needs
            // hash-stamped references nothing emits yet. Exiting 2 on those
            // would mean a perfectly healthy prefix always reports instrument
            // failure, which teaches an operator to ignore the code entirely.
            //
            // So 2 is reserved for the run failing (unreadable prefix, a parse
            // that could not happen), which is the `Err` path in `main`. The
            // three-valued discipline is not weakened: every unmeasured verdict
            // is still printed as could_not_measure, counted on its own line,
            // and carried in --json. --strict is for a caller that wants any
            // unmeasured to be non-zero, which is the right default for a
            // nightly and the wrong one for a human at a terminal.
            Ok(if report.failed() > 0 {
                exit::FINDINGS
            } else if *strict && report.unmeasured() > 0 {
                exit::FINDINGS
            } else {
                exit::CLEAN
            })
        }
        Cmd::V2Fsck { json, strict } => {
            let r = v2::check(&ds, &ds.namespace_id).await?;
            if r.chain_entries == 0 && r.wal_commits == 0 {
                anyhow::bail!(
                    "no v2 chain or WAL under ns/{}/ — the namespace is empty or the target is wrong",
                    ds.namespace_id
                );
            }
            if *json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                for s in &r.steps {
                    println!(
                        "I19 chain {:<6} {:<17} {}",
                        s.seq,
                        format!("{:?}", s.verdict),
                        s.detail
                    );
                }
                for f in &r.findings {
                    println!("I19 {f}");
                }
                if let Some((p, hex, ops)) = &r.wal_running {
                    println!("WAL running setsum at commit {p}: {hex} over {ops} ops");
                }
                println!(
                    "\n{} chain entries, {} WAL commits, {} failed, {} could not be measured",
                    r.chain_entries,
                    r.wal_commits,
                    r.failed(),
                    r.unmeasured()
                );
            }
            Ok(if r.failed() > 0 || (*strict && r.unmeasured() > 0) {
                exit::FINDINGS
            } else {
                exit::CLEAN
            })
        }
        Cmd::Inspect => {
            println!(
                "{}",
                serde_json::to_string_pretty(&inspect::inspect(&ds).await?)?
            );
            Ok(exit::CLEAN)
        }
        Cmd::History {
            from_seq,
            to_seq,
            point,
            json,
        } => {
            let f = history::Filter {
                from_seq: *from_seq,
                to_seq: *to_seq,
                point_id: point.clone(),
            };
            let h = history::read(&ds, &f).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&h)?);
            } else {
                print!("{}", history::render(&h, &f));
            }
            // AN UNREADABLE SEGMENT IS A FINDING. The answer above is missing
            // whatever it held, so a filter that matched nothing may have
            // matched something in there. A torn tail is NOT a finding: it is
            // the expected shape of a writer that died mid-append and the
            // entries before it are intact.
            Ok(if h.unreadable_segments.is_empty() {
                exit::CLEAN
            } else {
                exit::FINDINGS
            })
        }
        Cmd::Snapshots { json } => {
            let s = snapshots::read(&ds).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print!("{}", snapshots::render(&s));
            }
            // An UNREADABLE chain entry is a finding: the ordering printed above
            // cannot be trusted, and the head may not be the one shown.
            Ok(if s.unreadable_entries.is_empty() {
                exit::CLEAN
            } else {
                exit::FINDINGS
            })
        }
        Cmd::Explain {
            before_seq,
            after_seq,
            at,
            json,
        } => {
            let spec = match (before_seq, after_seq, at) {
                (Some(s), None, None) => plan::TargetSpec::BeforeSeq(*s),
                (None, Some(s), None) => plan::TargetSpec::AfterSeq(*s),
                (None, None, Some(t)) => plan::TargetSpec::At(t.clone()),
                _ => anyhow::bail!("pass exactly one of --before-seq, --after-seq or --at"),
            };
            let p = plan::build(&ds, &spec).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&p)?);
            } else {
                print!("{}", plan::render(&p));
            }
            // A REFUSED PLAN IS A FINDING, NOT AN INSTRUMENT FAILURE. The tool
            // worked perfectly; the dataset cannot serve the request. Exiting 2
            // here would tell an operator the validator broke.
            Ok(if p.is_sound() {
                exit::CLEAN
            } else {
                exit::FINDINGS
            })
        }
        Cmd::Dump { index } => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            let n = inspect::dump_jsonl(&ds, index, &mut lock).await?;
            eprintln!("mvs: {n} row(s)");
            Ok(exit::CLEAN)
        }
    }
}
