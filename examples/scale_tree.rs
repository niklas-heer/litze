//! Warm in-memory read and compose latency on a 1,000,000-file tree.
//!
//! Run with `cargo run --locked --release --example scale_tree`. It takes no
//! arguments and refuses debug builds.
//!
//! The base holds 1,000 directories of 1,000 files each. Every file has
//! 1,024 deterministic bytes that start with its index and revision, so all
//! contents are distinct. Ten disjoint changes replace 50 files each; the 500
//! replaced files are spread evenly over the tree.
//!
//! 1. Reads: 100,000 distinct `View::read` hits on the base snapshot, visiting
//!    positions `i * 7919 mod 1,000,000` from `i = 0`, after 10,000 warmup
//!    hits on the next positions of the same permutation. Paths are built
//!    first; each hit is timed alone and its bytes are checked afterwards.
//! 2. Compose: `litze::compose` over the same frozen changes, 200 timed runs
//!    after 20 warmups. Only the call is timed; validation and drop are not.
//! 3. Repeat with moves to new paths to exercise destination lookups. This
//!    separate measurement does not contribute to the score.
//!
//! JSON gives nearest-rank p50, p95, p99 and max in nanoseconds.
//! Exit 1 for a correctness error or 2 for a missed target.

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use litze::{Candidate, CandidateId, Change, Snapshot, TreeId, View, compose};
use serde_json::json;

const FILE_BYTES: usize = 1024;
const READ_P95_LIMIT_NS: u64 = 10_000;
const COMPOSE_P95_LIMIT_NS: u64 = 10_000_000;

/// Sizes and run counts of one measurement.
#[derive(Clone, Copy, Debug)]
struct Fixture {
    dirs: usize,
    files_per_dir: usize,
    changes: usize,
    edits_per_change: usize,
    read_stride: usize,
    read_hits: usize,
    read_warmup: usize,
    compose_warmup: usize,
    compose_iters: usize,
}

const FULL: Fixture = Fixture {
    dirs: 1_000,
    files_per_dir: 1_000,
    changes: 10,
    edits_per_change: 50,
    read_stride: 7_919,
    read_hits: 100_000,
    read_warmup: 10_000,
    compose_warmup: 20,
    compose_iters: 200,
};

impl Fixture {
    const fn files(self) -> usize {
        self.dirs * self.files_per_dir
    }

    const fn edits(self) -> usize {
        self.changes * self.edits_per_change
    }

    /// File index of replacement `k`, evenly spread over the tree.
    const fn edit_index(self, k: usize) -> usize {
        k * (self.files() / self.edits())
    }

    /// Replacement `k` belongs to change `k mod changes`.
    const fn edit_change(self, k: usize) -> usize {
        k % self.changes
    }

    /// File index at permutation position `i`.
    const fn read_index(self, i: usize) -> usize {
        (i % self.files()) * self.read_stride % self.files()
    }

    fn path(self, index: usize) -> String {
        format!(
            "d{:04}/f{:04}.dat",
            index / self.files_per_dir,
            index % self.files_per_dir
        )
    }
}

/// 1 KiB unique to `(index, revision)`; revision 0 is the base.
fn content(index: usize, revision: usize) -> [u8; FILE_BYTES] {
    let header = (index as u64).to_le_bytes();
    let rev = u8::try_from(revision).unwrap_or(u8::MAX);
    let seed = index
        .wrapping_mul(31)
        .wrapping_add(revision.wrapping_mul(17));
    std::array::from_fn(|offset| match offset {
        0..8 => header.get(offset).copied().unwrap_or(0),
        8 => rev,
        _ => u8::try_from(seed.wrapping_add(offset.wrapping_mul(7)) % 251).unwrap_or(0),
    })
}

/// Nearest-rank percentile of sorted nanosecond samples.
fn percentile(sorted: &[u64], pct: usize) -> Result<u64, String> {
    let rank = (sorted.len() * pct).div_ceil(100);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .ok_or_else(|| "percentile of empty sample set".to_string())
}

#[derive(Clone, Copy, Debug)]
struct Stats {
    samples: usize,
    p50: u64,
    p95: u64,
    p99: u64,
    max: u64,
}

impl Stats {
    fn from_samples(mut samples: Vec<u64>) -> Result<Self, String> {
        samples.sort_unstable();
        Ok(Self {
            samples: samples.len(),
            p50: percentile(&samples, 50)?,
            p95: percentile(&samples, 95)?,
            p99: percentile(&samples, 99)?,
            max: percentile(&samples, 100)?,
        })
    }

    fn json(self) -> serde_json::Value {
        json!({
            "samples": self.samples,
            "p50": self.p50,
            "p95": self.p95,
            "p99": self.p99,
            "max": self.max,
        })
    }
}

fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn build_base(fx: Fixture) -> Snapshot {
    Snapshot::new((0..fx.files()).map(|index| (fx.path(index), content(index, 0))))
}

fn build_changes(fx: Fixture, base: &Snapshot) -> Vec<Change> {
    let mut workspaces: Vec<_> = (0..fx.changes)
        .map(|c| base.fork(format!("change-{c:02}")))
        .collect();
    for k in 0..fx.edits() {
        let change = fx.edit_change(k);
        let index = fx.edit_index(k);
        if let Some(ws) = workspaces.get_mut(change) {
            ws.write(fx.path(index), content(index, change + 1));
        }
    }
    workspaces.iter().map(litze::Workspace::change).collect()
}

/// Checks every replacement, the untouched base, the edit count and one
/// unchanged file.
fn validate(
    fx: Fixture,
    base: &Snapshot,
    base_tree: TreeId,
    candidate: &Candidate,
) -> Result<(), String> {
    if base.tree_id() != base_tree || base.len() != fx.files() {
        return Err("base snapshot changed".into());
    }
    let edits = candidate.edits().count();
    if edits != fx.edits() {
        return Err(format!("expected {} edits, got {edits}", fx.edits()));
    }
    for k in 0..fx.edits() {
        let index = fx.edit_index(k);
        let path = fx.path(index);
        if candidate.read(&path) != Some(&content(index, fx.edit_change(k) + 1)[..]) {
            return Err(format!("{path}: wrong replacement in candidate"));
        }
        if base.read(&path) != Some(&content(index, 0)[..]) {
            return Err(format!("{path}: base content changed"));
        }
    }
    let unchanged = fx.edit_index(0) + 1;
    if (0..fx.edits()).any(|k| fx.edit_index(k) == unchanged)
        || candidate.read(&fx.path(unchanged)) != Some(&content(unchanged, 0)[..])
    {
        return Err("no unchanged file reads its base content".into());
    }
    Ok(())
}

/// Composes, validates and checks that the identity ignores change order.
fn expected_candidate(
    fx: Fixture,
    base: &Snapshot,
    changes: &[Change],
) -> Result<CandidateId, String> {
    let tree = base.tree_id();
    let first = compose(base, changes).map_err(|err| format!("compose: {err}"))?;
    validate(fx, base, tree, &first)?;
    let again = compose(base, changes).map_err(|err| format!("compose: {err}"))?;
    let reversed: Vec<Change> = changes.iter().rev().cloned().collect();
    let flipped = compose(base, &reversed).map_err(|err| format!("compose: {err}"))?;
    validate(fx, base, tree, &flipped)?;
    if again.id() != first.id() || flipped.id() != first.id() {
        return Err("candidate ID is not deterministic".into());
    }
    Ok(first.id())
}

fn measure_reads(fx: Fixture, base: &Snapshot) -> Result<Stats, String> {
    let view: &dyn View = base;
    let warmup: Vec<String> = (fx.read_hits..fx.read_hits + fx.read_warmup)
        .map(|i| fx.path(fx.read_index(i)))
        .collect();
    let keys: Vec<(usize, String)> = (0..fx.read_hits)
        .map(|i| {
            let index = fx.read_index(i);
            (index, fx.path(index))
        })
        .collect();
    for key in &warmup {
        black_box(view.read(black_box(key)));
    }
    let mut samples = Vec::with_capacity(keys.len());
    let mut hits = Vec::with_capacity(keys.len());
    for (_, key) in &keys {
        let start = Instant::now();
        let bytes = black_box(view.read(black_box(key)));
        samples.push(nanos(start));
        hits.push(bytes);
    }
    for ((index, key), bytes) in keys.iter().zip(&hits) {
        if *bytes != Some(&content(*index, 0)[..]) {
            return Err(format!("{key}: read returned wrong bytes"));
        }
    }
    let mut distinct: Vec<usize> = keys.iter().map(|(index, _)| *index).collect();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() != fx.read_hits {
        return Err("read keys are not distinct".into());
    }
    Stats::from_samples(samples)
}

fn measure_moves(fx: Fixture, base: &Snapshot) -> Result<Stats, String> {
    let mut workspaces: Vec<_> = (0..fx.changes)
        .map(|c| base.fork(format!("move-{c:02}")))
        .collect();
    let mut moves = Vec::new();
    for k in 0..fx.edits() {
        let from = fx.path(fx.edit_index(k));
        let to = format!("{from}.new");
        workspaces
            .get_mut(fx.edit_change(k))
            .ok_or("missing workspace")?
            .rename(&from, &to)
            .map_err(|e| e.to_string())?;
        moves.push((from, to));
    }
    let changes: Vec<_> = workspaces.iter().map(litze::Workspace::change).collect();
    measure_compose(fx, base, &changes, |candidate| {
        if candidate.edits().count() != 2 * moves.len() {
            return Err("wrong edit count for moves".into());
        }
        for (from, to) in &moves {
            let original = base.read(from).ok_or("missing move source")?;
            if candidate.read(from).is_some()
                || candidate.read(to) != Some(original)
                || base.read(to).is_some()
            {
                return Err(format!("invalid move {from} -> {to}"));
            }
        }
        Ok(())
    })
}

fn measure_compose(
    fx: Fixture,
    base: &Snapshot,
    changes: &[Change],
    check: impl Fn(&Candidate) -> Result<(), String>,
) -> Result<Stats, String> {
    let mut samples = Vec::with_capacity(fx.compose_iters);
    for round in 0..fx.compose_warmup + fx.compose_iters {
        let start = Instant::now();
        let result = compose(black_box(base), black_box(changes));
        let elapsed = nanos(start);
        let candidate = result.map_err(|err| format!("compose: {err}"))?;
        check(&candidate)?;
        if round >= fx.compose_warmup {
            samples.push(elapsed);
        }
        drop(black_box(candidate));
    }
    Stats::from_samples(samples)
}

struct Report {
    tree: TreeId,
    candidate: CandidateId,
    read: Stats,
    compose: Stats,
    moves: Stats,
}

impl Report {
    fn passed(&self) -> bool {
        self.read.p95 <= READ_P95_LIMIT_NS && self.compose.p95 <= COMPOSE_P95_LIMIT_NS
    }
}

fn run(fx: Fixture) -> Result<Report, String> {
    if fx.files() % fx.edits() != 0 || fx.files() / fx.edits() < 2 {
        return Err("edits must divide the tree with gaps".into());
    }
    let base = build_base(fx);
    if base.len() != fx.files() {
        return Err(format!("expected {} files, got {}", fx.files(), base.len()));
    }
    let changes = build_changes(fx, &base);
    let candidate = expected_candidate(fx, &base, &changes)?;
    let read = measure_reads(fx, &base)?;
    let tree = base.tree_id();
    let compose = measure_compose(fx, &base, &changes, |result| {
        if result.id() != candidate {
            return Err("compose returned a different candidate ID".into());
        }
        validate(fx, &base, tree, result)
    })?;
    Ok(Report {
        tree: base.tree_id(),
        candidate,
        read,
        compose,
        moves: measure_moves(fx, &base)?,
    })
}

fn report_json(fx: Fixture, report: &Report) -> serde_json::Value {
    json!({
        "passed": report.passed(),
        "tree_id": report.tree.to_string(),
        "candidate_id": report.candidate.to_string(),
        "sizes": {
            "dirs": fx.dirs,
            "files_per_dir": fx.files_per_dir,
            "files": fx.files(),
            "file_bytes": FILE_BYTES,
            "total_bytes": fx.files() * FILE_BYTES,
            "changes": fx.changes,
            "edits_per_change": fx.edits_per_change,
            "edits": fx.edits(),
        },
        "operations": {
            "read": {
                "api": "View::read on Snapshot",
                "hits": fx.read_hits,
                "warmup": fx.read_warmup,
                "stride": fx.read_stride,
            },
            "compose": {
                "api": "litze::compose",
                "iterations": fx.compose_iters,
                "warmup": fx.compose_warmup,
            },
        },
        "read_ns": report.read.json(),
        "compose_ns": report.compose.json(),
        "compose_moves_ns": report.moves.json(),
        "thresholds": {
            "read_p95_limit_ns": READ_P95_LIMIT_NS,
            "read_p95_met": report.read.p95 <= READ_P95_LIMIT_NS,
            "compose_p95_limit_ns": COMPOSE_P95_LIMIT_NS,
            "compose_p95_met": report.compose.p95 <= COMPOSE_P95_LIMIT_NS,
        },
    })
}

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!("scale_tree takes no arguments");
        return ExitCode::FAILURE;
    }
    if cfg!(debug_assertions) {
        eprintln!("scale_tree: debug build refused; use --release");
        return ExitCode::FAILURE;
    }
    match run(FULL) {
        Ok(report) => {
            println!("{}", report_json(FULL, &report));
            if report.passed() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(err) => {
            eprintln!("scale_tree failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Fixture = Fixture {
        dirs: 4,
        files_per_dir: 25,
        changes: 2,
        edits_per_change: 5,
        read_stride: 7,
        read_hits: 60,
        read_warmup: 10,
        compose_warmup: 1,
        compose_iters: 3,
    };

    #[test]
    fn contents_are_distinct_and_full_size() {
        let mut all: Vec<[u8; FILE_BYTES]> = (0..SMALL.files())
            .flat_map(|index| (0..=SMALL.changes).map(move |rev| content(index, rev)))
            .collect();
        let total = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), total);
        assert_eq!(content(3, 1), content(3, 1));
    }

    #[test]
    fn read_order_is_a_permutation() {
        let mut seen: Vec<usize> = (0..SMALL.files()).map(|i| SMALL.read_index(i)).collect();
        assert_eq!(seen.first(), Some(&0));
        seen.sort_unstable();
        assert!(seen.into_iter().eq(0..SMALL.files()));
        assert_eq!(FULL.read_index(1), 7_919);
    }

    #[test]
    fn edits_are_disjoint_and_spread() {
        let mut indices: Vec<usize> = (0..SMALL.edits()).map(|k| SMALL.edit_index(k)).collect();
        assert_eq!(indices.last(), Some(&90));
        indices.dedup();
        assert_eq!(indices.len(), SMALL.edits());
        assert_eq!(FULL.edits(), 500);
        assert_eq!(FULL.edit_index(499), 998_000);
    }

    #[test]
    fn nearest_rank_percentiles() -> Result<(), String> {
        let stats = Stats::from_samples((1..=100).rev().collect())?;
        assert_eq!(
            (stats.p50, stats.p95, stats.p99, stats.max),
            (50, 95, 99, 100)
        );
        assert!(percentile(&[], 50).is_err());
        Ok(())
    }

    #[test]
    fn small_fixture_runs_and_is_deterministic() -> Result<(), String> {
        let first = run(SMALL)?;
        let second = run(SMALL)?;
        assert_eq!(first.tree, second.tree);
        assert_eq!(first.candidate, second.candidate);
        assert_eq!(first.read.samples, SMALL.read_hits);
        assert_eq!(first.compose.samples, SMALL.compose_iters);
        assert_eq!(first.moves.samples, SMALL.compose_iters);
        let json = report_json(SMALL, &first);
        assert_eq!(json.pointer("/sizes/edits"), Some(&json!(10)));
        assert_eq!(
            json.get("candidate_id"),
            Some(&json!(first.candidate.to_string()))
        );
        Ok(())
    }

    #[test]
    fn validation_rejects_a_partial_candidate() -> Result<(), String> {
        let base = build_base(SMALL);
        let changes = build_changes(SMALL, &base);
        let partial =
            compose(&base, changes.get(..1).unwrap_or_default()).map_err(|err| err.to_string())?;
        assert!(validate(SMALL, &base, base.tree_id(), &partial).is_err());
        Ok(())
    }
}
