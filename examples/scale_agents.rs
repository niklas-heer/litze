//! Throughput and retained memory of 100 live agents on one shared snapshot.
//!
//! Run with `cargo run --locked --release --example scale_agents` on Linux.
//!
//! The base holds 100,000 distinct 1 KiB files. 100 OS threads each keep a
//! private [`Workspace`] and their latest [`Change`] for the whole run, and
//! each owns one fixed file. In every synchronized round each worker reads its
//! file, checks the previous version, writes the next deterministic 1 KiB
//! version and freezes the workspace. The coordinator composes all 100 latest
//! changes and verifies every new content, the exact edit count and that the
//! base is unchanged. 20 warmup rounds precede 200 measured rounds. A round's
//! clock includes replacing the previous round's state. Throughput divides
//! all measured updates by wall time across the complete loop, excluding
//! thread creation, shutdown and memory sampling.
//!
//! Memory is `Anonymous` from `/proc/self/smaps_rollup`, read after building
//! the base (before spawning threads), after warmup and at the end, while
//! every worker is alive and parked and the coordinator retains the latest
//! changes and candidate. Deltas are signed and relative to the base sample.
//!
//! Prints JSON. Exit codes: 0 all thresholds met, 1 setup or correctness
//! failure, 2 a threshold was missed.

use std::hint::black_box;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litze::{Candidate, Change, Snapshot, TreeId, View, Workspace, compose};
use serde_json::{Value, json};

const FILE_BYTES: usize = 1024;
const MIN_UPDATES_PER_SEC: f64 = 5000.0;
const MAX_P95_ROUND: Duration = Duration::from_millis(25);
const MAX_RETAINED_KIB: i64 = 64 * 1024;
const SMAPS: &str = "/proc/self/smaps_rollup";

#[derive(Clone, Copy)]
struct Config {
    files: usize,
    agents: usize,
    warmup: u64,
    rounds: u64,
    timeout: Duration,
}

const FULL: Config = Config {
    files: 100_000,
    agents: 100,
    warmup: 20,
    rounds: 200,
    timeout: Duration::from_secs(120),
};

/// Raw results of one run.
struct Outcome {
    round_ns: Vec<u64>,
    elapsed_ns: u64,
    /// Memory after the base, after warmup and at the end, in KiB.
    memory_kib: [u64; 3],
}

type Reply = (usize, Result<Change, String>);

fn main() -> ExitCode {
    if cfg!(debug_assertions) {
        eprintln!("scale_agents: debug build rejected; use --release");
        return ExitCode::FAILURE;
    }
    if std::env::args_os().len() > 1 {
        eprintln!("scale_agents: takes no arguments");
        return ExitCode::FAILURE;
    }
    match run(FULL, &mut anonymous_kib).and_then(|outcome| report(FULL, &outcome)) {
        Ok((report, passed)) => {
            println!("{report}");
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(err) => {
            eprintln!("scale_agents failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn path(file: usize) -> String {
    format!("src/f{file:06}.txt")
}

/// The single file a worker owns. Distinct per agent.
const fn owned_file(cfg: Config, agent: usize) -> usize {
    agent * (cfg.files / cfg.agents)
}

/// Deterministic, distinct 1 KiB content for `file` at `version`.
fn content(file: usize, version: u64) -> Vec<u8> {
    let mut out = format!("file {file} version {version}\n").into_bytes();
    let mut state = (file as u64) << 32 ^ version ^ 0x9E37_79B9_7F4A_7C15;
    while out.len() < FILE_BYTES {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(FILE_BYTES);
    out
}

fn build_base(cfg: Config) -> Snapshot {
    Snapshot::new((0..cfg.files).map(|file| (path(file), content(file, 0))))
}

/// One agent update: check the previous version, write the next, freeze.
fn agent_step(
    workspace: &mut Workspace,
    path: &str,
    file: usize,
    version: u64,
) -> Result<Change, String> {
    let previous = version
        .checked_sub(1)
        .ok_or_else(|| "versions start at 1".to_string())?;
    if workspace.read(path) != Some(content(file, previous).as_slice()) {
        return Err(format!(
            "{path}: expected version {previous} before round {version}"
        ));
    }
    // Also cross the overlay into the shared base on every round.
    if workspace.read(&self::path(file + 1)) != Some(content(file + 1, 0).as_slice()) {
        return Err(format!("{path}: neighbour changed in workspace"));
    }
    workspace.write(path, content(file, version));
    Ok(workspace.change())
}

/// Compose the round's changes (sorted by agent) and verify the candidate.
fn verify_round(
    cfg: Config,
    base: &Snapshot,
    base_tree: TreeId,
    version: u64,
    changes: &[Change],
) -> Result<Candidate, String> {
    if changes.len() != cfg.agents {
        return Err(format!(
            "{} changes for {} agents",
            changes.len(),
            cfg.agents
        ));
    }
    for change in changes {
        if change.base_tree() != base_tree || change.edits().count() != 1 {
            return Err(format!("{}: wrong base or edit count", change.name()));
        }
    }
    let candidate = compose(base, changes).map_err(|err| err.to_string())?;
    let edits = candidate.edits().count();
    if edits != cfg.agents {
        return Err(format!(
            "candidate has {edits} edits, expected {}",
            cfg.agents
        ));
    }
    for agent in 0..cfg.agents {
        let file = owned_file(cfg, agent);
        let at = path(file);
        if candidate.read(&at) != Some(content(file, version).as_slice()) {
            return Err(format!("{at}: candidate lacks version {version}"));
        }
        if base.read(&at) != Some(content(file, 0).as_slice()) {
            return Err(format!("{at}: base changed"));
        }
        let neighbour = file + 1;
        if candidate.read(&path(neighbour)) != Some(content(neighbour, 0).as_slice()) {
            return Err(format!("{}: untouched file changed", path(neighbour)));
        }
    }
    if base.tree_id() != base_tree || base.len() != cfg.files {
        return Err("base snapshot changed".into());
    }
    Ok(candidate)
}

fn worker(
    agent: usize,
    mut workspace: Workspace,
    file: usize,
    commands: &Receiver<u64>,
    replies: &Sender<Reply>,
) {
    let at = path(file);
    let mut latest: Option<Change> = None;
    // Parked in `recv` between rounds; dropping the sender stops the worker.
    while let Ok(version) = commands.recv() {
        let result = agent_step(&mut workspace, &at, file, version);
        if let Ok(change) = &result {
            latest = Some(change.clone());
        }
        black_box((&workspace, &latest));
        if replies.send((agent, result)).is_err() {
            break;
        }
    }
}

/// Run one synchronized round: every worker updates, then compose and verify.
fn round(
    cfg: Config,
    base: &Snapshot,
    base_tree: TreeId,
    version: u64,
    commands: &[Sender<u64>],
    replies: &Receiver<Reply>,
) -> Result<(Vec<Change>, Candidate), String> {
    for (agent, command) in commands.iter().enumerate() {
        command
            .send(version)
            .map_err(|_| format!("agent {agent} stopped"))?;
    }
    let mut slots: Vec<Option<Change>> = vec![None; cfg.agents];
    for _ in 0..cfg.agents {
        let (agent, result) = replies
            .recv_timeout(cfg.timeout)
            .map_err(|err| format!("round {version}: {err}"))?;
        let change = result.map_err(|err| format!("agent {agent}: {err}"))?;
        let slot = slots
            .get_mut(agent)
            .ok_or_else(|| format!("unknown agent {agent}"))?;
        if slot.replace(change).is_some() {
            return Err(format!("agent {agent} replied twice in round {version}"));
        }
    }
    let changes = slots
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or("missing reply")?;
    let candidate = verify_round(cfg, base, base_tree, version, &changes)?;
    Ok((changes, candidate))
}

fn run(cfg: Config, probe: &mut dyn FnMut() -> Result<u64, String>) -> Result<Outcome, String> {
    if cfg.agents == 0 || cfg.files / cfg.agents < 2 || cfg.rounds == 0 {
        return Err("need agents, at least two files per agent and measured rounds".into());
    }
    let base = build_base(cfg);
    let base_tree = base.tree_id();
    let base_kib = probe()?;

    let (reply_tx, replies) = channel::<Reply>();
    let mut commands = Vec::with_capacity(cfg.agents);
    let mut handles: Vec<JoinHandle<()>> = Vec::with_capacity(cfg.agents);
    let mut spawned = Ok(());
    for agent in 0..cfg.agents {
        let (tx, rx) = channel::<u64>();
        let workspace = base.fork(format!("agent-{agent:03}"));
        let file = owned_file(cfg, agent);
        let reply = reply_tx.clone();
        match thread::Builder::new()
            .name(format!("agent-{agent:03}"))
            .spawn(move || worker(agent, workspace, file, &rx, &reply))
        {
            Ok(handle) => {
                commands.push(tx);
                handles.push(handle);
            }
            Err(err) => {
                spawned = Err(format!("spawn agent {agent}: {err}"));
                break;
            }
        }
    }
    drop(reply_tx);

    let result = spawned.and_then(|()| {
        let mut retained = None;
        for version in 1..=cfg.warmup {
            retained = Some(round(cfg, &base, base_tree, version, &commands, &replies)?);
        }
        let warm_kib = probe()?;
        let mut round_ns =
            Vec::with_capacity(usize::try_from(cfg.rounds).map_err(|e| e.to_string())?);
        let measured = Instant::now();
        for version in cfg.warmup + 1..=cfg.warmup + cfg.rounds {
            let start = Instant::now();
            let state = round(cfg, &base, base_tree, version, &commands, &replies)?;
            retained = Some(black_box(state));
            let elapsed = start.elapsed();
            round_ns.push(u64::try_from(elapsed.as_nanos()).map_err(|err| err.to_string())?);
        }
        let elapsed_ns = u64::try_from(measured.elapsed().as_nanos()).map_err(|e| e.to_string())?;
        let end_kib = probe()?;
        black_box((&base, &retained));
        Ok(Outcome {
            round_ns,
            elapsed_ns,
            memory_kib: [base_kib, warm_kib, end_kib],
        })
    });

    drop(commands);
    let mut panicked = 0;
    for handle in handles {
        if handle.join().is_err() {
            panicked += 1;
        }
    }
    let outcome = result?;
    if panicked > 0 {
        return Err(format!("{panicked} workers panicked"));
    }
    Ok(outcome)
}

/// Nearest-rank percentile of sorted samples.
fn percentile(sorted: &[u64], pct: usize) -> Result<u64, String> {
    let rank = (sorted.len() * pct).div_ceil(100);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .ok_or_else(|| "percentile of empty sample set".to_string())
}

fn signed_delta(base: u64, sample: u64) -> Result<i64, String> {
    let base = i64::try_from(base).map_err(|err| err.to_string())?;
    let sample = i64::try_from(sample).map_err(|err| err.to_string())?;
    sample
        .checked_sub(base)
        .ok_or_else(|| "memory delta overflow".to_string())
}

#[allow(clippy::cast_precision_loss)]
fn per_second(updates: u64, total_ns: u64) -> f64 {
    updates as f64 * 1e9 / total_ns as f64
}

fn report(cfg: Config, outcome: &Outcome) -> Result<(Value, bool), String> {
    let agents = u64::try_from(cfg.agents).map_err(|err| err.to_string())?;
    let updates = agents * cfg.rounds;
    let total_ns = outcome.elapsed_ns;
    if total_ns == 0 {
        return Err("measured zero elapsed time".into());
    }
    let rate = per_second(updates, total_ns);
    let mut sorted = outcome.round_ns.clone();
    sorted.sort_unstable();
    let p95 = percentile(&sorted, 95)?;
    let [base_kib, warm_kib, end_kib] = outcome.memory_kib;
    let warm_delta = signed_delta(base_kib, warm_kib)?;
    let end_delta = signed_delta(base_kib, end_kib)?;
    let p95_limit = u64::try_from(MAX_P95_ROUND.as_nanos()).map_err(|err| err.to_string())?;
    let (rate_ok, p95_ok, memory_ok) = (
        rate >= MIN_UPDATES_PER_SEC,
        p95 <= p95_limit,
        end_delta <= MAX_RETAINED_KIB,
    );
    let passed = rate_ok && p95_ok && memory_ok;
    let value = json!({
        "scenario": {
            "files": cfg.files, "file_bytes": FILE_BYTES, "agents": cfg.agents,
            "warmup_rounds": cfg.warmup, "measured_rounds": cfg.rounds,
        },
        "throughput": { "updates": updates, "elapsed_ns": total_ns, "updates_per_sec": rate },
        "round_ns": {
            "p50": percentile(&sorted, 50)?, "p95": p95, "p99": percentile(&sorted, 99)?,
            "max": sorted.last().copied(), "samples": outcome.round_ns,
        },
        "memory": {
            "metric": format!("{SMAPS}:Anonymous"),
            "base_kib": base_kib, "after_warmup_kib": warm_kib, "end_kib": end_kib,
            "after_warmup_delta_kib": warm_delta, "end_delta_kib": end_delta,
            "since_warmup_kib": signed_delta(warm_kib, end_kib)?,

        },
        "thresholds": {
            "min_updates_per_sec": { "limit": MIN_UPDATES_PER_SEC, "passed": rate_ok },
            "max_p95_round_ns": { "limit": p95_limit, "passed": p95_ok },
            "max_end_delta_kib": { "limit": MAX_RETAINED_KIB, "passed": memory_ok },
        },
        "passed": passed,
    });
    Ok((value, passed))
}

fn parse_anonymous(text: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let mut parts = line.strip_prefix("Anonymous:")?.split_whitespace();
        let kib = parts.next()?.parse().ok()?;
        (parts.next()? == "kB").then_some(kib)
    })
}

/// Linux only. No fallback metric: a missing field is an error.
fn anonymous_kib() -> Result<u64, String> {
    let text = std::fs::read_to_string(SMAPS)
        .map_err(|err| format!("read {SMAPS} (Linux required): {err}"))?;
    parse_anonymous(&text).ok_or_else(|| format!("no Anonymous field in {SMAPS}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Config = Config {
        files: 64,
        agents: 8,
        warmup: 2,
        rounds: 5,
        timeout: Duration::from_secs(30),
    };

    #[test]
    fn small_run_records_every_round_and_memory_sample() -> Result<(), String> {
        let mut samples = [1000_u64, 1500, 900].into_iter();
        let mut probe = || samples.next().ok_or_else(|| "extra probe".to_string());
        let mut outcome = run(SMALL, &mut probe)?;
        assert_eq!(outcome.round_ns.len(), 5);
        assert_eq!(outcome.memory_kib, [1000, 1500, 900]);
        // A gap between rounds counts against throughput.
        outcome.elapsed_ns = 2_000_000_000;
        let (value, _) = report(SMALL, &outcome)?;
        assert_eq!(
            value.pointer("/throughput/updates_per_sec"),
            Some(&json!(20.0))
        );
        assert_eq!(value.pointer("/throughput/updates"), Some(&json!(40)));
        assert_eq!(
            value.pointer("/memory/after_warmup_delta_kib"),
            Some(&json!(500))
        );
        assert_eq!(value.pointer("/memory/end_delta_kib"), Some(&json!(-100)));
        assert_eq!(
            value.pointer("/memory/since_warmup_kib"),
            Some(&json!(-600))
        );
        assert_eq!(
            value
                .pointer("/round_ns/samples")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(5)
        );
        Ok(())
    }

    #[test]
    fn contents_are_distinct_and_sized() {
        let a = content(1, 0);
        assert_eq!(a.len(), FILE_BYTES);
        assert_ne!(a, content(2, 0));
        assert_ne!(a, content(1, 1));
        assert_eq!(a, content(1, 0));
    }

    #[test]
    fn stale_workspace_is_rejected() {
        let base = build_base(SMALL);
        let mut workspace = base.fork("a");
        assert!(agent_step(&mut workspace, &path(0), 0, 2).is_err());
        assert!(agent_step(&mut workspace, &path(0), 0, 1).is_ok());
        assert!(agent_step(&mut workspace, &path(0), 0, 1).is_err());
    }

    #[test]
    fn verification_rejects_missing_or_wrong_changes() -> Result<(), String> {
        let base = build_base(SMALL);
        let tree = base.tree_id();
        let mut changes = Vec::new();
        for agent in 0..SMALL.agents {
            let file = owned_file(SMALL, agent);
            let mut workspace = base.fork(format!("agent-{agent}"));
            changes.push(agent_step(&mut workspace, &path(file), file, 1)?);
        }
        assert!(verify_round(SMALL, &base, tree, 1, &changes).is_ok());
        assert!(verify_round(SMALL, &base, tree, 2, &changes).is_err());
        assert!(verify_round(SMALL, &base, tree, 1, changes.get(1..).unwrap_or(&[])).is_err());
        Ok(())
    }

    #[test]
    fn accounting_parses_and_rejects_bad_input() {
        let text = "Rss: 10 kB\nAnonymous:   4242 kB\n";
        assert_eq!(parse_anonymous(text), Some(4242));
        assert_eq!(parse_anonymous("Anonymous: 1 MB\n"), None);
        assert_eq!(parse_anonymous("Rss: 1 kB\n"), None);
        assert_eq!(signed_delta(10, 4), Ok(-6));
        assert_eq!(percentile(&[1, 2, 3, 4], 50), Ok(2));
        assert_eq!(percentile(&[1, 2, 3, 4], 99), Ok(4));
        assert!(percentile(&[], 50).is_err());
    }
}
