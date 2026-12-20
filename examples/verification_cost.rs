//! Unscored timing of Litze operations that `examples/score.rs` leaves out.
//!
//! Run with `cargo run --locked --release --example verification_cost`.
//!
//! 1. Retry diagnosis: three changes (A raises retry attempts, B raises the
//!    HTTP timeout, C edits docs) against a check that rejects
//!    attempts x timeout above 6. The base is 2x2, so A and B pass alone and
//!    fail together (3x3). All eight selections fit the budget; the example
//!    validates that the search completes and reports only A+B as minimal.
//! 2. Bounded diagnosis: ten one-edit changes on 1,000 1 KiB files with a
//!    budget of 64 selections out of 1,024. The search must report itself as
//!    incomplete. The only possible minimal failure is agent-00 + agent-01.
//! 3. Accepted path: ten changes of 50 edits each on 10,000 1 KiB files.
//!    Freezing workspaces into changes, composing, checking every file and
//!    accepting (which materializes a snapshot) are timed as separate stages.
//!    One combined measurement starts with frozen revisions. Another starts
//!    with edited workspaces. Neither times creating the base or writing edits.
//! 4. Count untested combinations with 20 changes, one conflicting pair,
//!    and a budget of two. Repeat with an unrelated rename.
//!
//! Each stage reports p50, p95, p99 and max wall-clock time. Results are not
//! scored and depend on the machine; compare runs on the same host only.

use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use litze::diagnosis::diagnose;
use litze::{Change, Check, Snapshot, View, Workspace, compose};

const FILE_BYTES: usize = 1024;

const RETRY_BUDGET: usize = 8;
const RETRY_LIMIT: u32 = 6;
const RETRY_WARMUP: usize = 20;
const RETRY_ITERS: usize = 200;

const BOUNDED_FILES: usize = 1000;
const BOUNDED_CHANGES: usize = 10;
const BOUNDED_BUDGET: usize = 64;
const BOUNDED_WARMUP: usize = 5;
const BOUNDED_ITERS: usize = 100;

const ACCEPT_FILES: usize = 10_000;
const ACCEPT_CHANGES: usize = 10;
const ACCEPT_EDITS: usize = 50;
const ACCEPT_WARMUP: usize = 5;
const ACCEPT_ITERS: usize = 100;

struct Stats {
    label: String,
    iters: usize,
    p50: Duration,
    p95: Duration,
    p99: Duration,
    max: Duration,
}

fn main() -> ExitCode {
    match run() {
        Ok(rows) => {
            print_report(&rows);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("verification_cost failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<Vec<Stats>, String> {
    if cfg!(debug_assertions) {
        eprintln!("warning: debug build; use --release for meaningful numbers");
    }
    let mut rows = accepted_path()?;
    rows.push(retry_diagnosis()?);
    rows.push(bounded_diagnosis()?);
    rows.push(conflict_diagnosis(false)?);
    rows.push(conflict_diagnosis(true)?);
    Ok(rows)
}

/// Times `routine` on a fresh value from `setup`. Only `routine` is timed;
/// its output is dropped after the clock stops.
fn measure<S, T>(
    label: impl Into<String>,
    warmup: usize,
    iters: usize,
    mut setup: impl FnMut() -> S,
    mut routine: impl FnMut(S) -> Result<T, String>,
) -> Result<Stats, String> {
    let label = label.into();
    for _ in 0..warmup {
        let input = setup();
        drop(black_box(routine(black_box(input))?));
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let input = setup();
        let start = Instant::now();
        let output = routine(black_box(input))?;
        let elapsed = start.elapsed();
        drop(black_box(output));
        samples.push(elapsed);
    }
    samples.sort_unstable();
    let max = samples
        .last()
        .copied()
        .ok_or_else(|| format!("{label}: no samples"))?;
    Ok(Stats {
        iters,
        p50: percentile(&samples, 50)?,
        p95: percentile(&samples, 95)?,
        p99: percentile(&samples, 99)?,
        max,
        label,
    })
}

/// Nearest-rank percentile of sorted samples.
fn percentile(sorted: &[Duration], pct: usize) -> Result<Duration, String> {
    let rank = (sorted.len() * pct).div_ceil(100);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .ok_or_else(|| "percentile of empty sample set".to_string())
}

// --- Retry diagnosis -------------------------------------------------------

fn parse_value(view: &dyn View, path: &str, key: &str) -> Result<u32, String> {
    let text = view
        .read_str(path)
        .ok_or_else(|| format!("{path} is missing"))?;
    text.strip_prefix(key)
        .and_then(|rest| rest.trim().strip_prefix('='))
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(|| format!("{path} has no {key} value"))
}

fn retry_check() -> Check {
    Check::new("retry-budget", |view| {
        let attempts = parse_value(view, "retry", "attempts")?;
        let timeout = parse_value(view, "http", "timeout")?;
        let total = attempts.saturating_mul(timeout);
        if total > RETRY_LIMIT {
            Err(format!("{attempts}x{timeout} exceeds {RETRY_LIMIT}"))
        } else {
            Ok(())
        }
    })
}

fn retry_diagnosis() -> Result<Stats, String> {
    let base = Snapshot::new([
        ("retry", "attempts = 2"),
        ("http", "timeout = 2"),
        ("docs/retry.md", "Retries twice."),
    ]);
    let mut a = base.fork("A");
    a.write("retry", "attempts = 3");
    let mut b = base.fork("B");
    b.write("http", "timeout = 3");
    let mut c = base.fork("C");
    c.write("docs/retry.md", "Retries up to three times.");
    let changes = [a.change(), b.change(), c.change()];
    let check = retry_check();

    let diagnosis = diagnose(&base, &changes, &check, RETRY_BUDGET)
        .map_err(|err| format!("retry diagnosis failed: {err}"))?;
    if !diagnosis.complete
        || diagnosis.evaluated != RETRY_BUDGET
        || diagnosis.checks_run != RETRY_BUDGET
        || diagnosis.untested != Some(0)
    {
        return Err("retry diagnosis did not cover all eight selections".into());
    }
    let expected = vec![vec!["A".to_string(), "B".to_string()]];
    if diagnosis.minimal_failing != expected {
        return Err(format!(
            "retry diagnosis expected {expected:?}, got {:?}",
            diagnosis.minimal_failing
        ));
    }

    measure(
        "diagnose: retry, 3 changes, all 8 selections",
        RETRY_WARMUP,
        RETRY_ITERS,
        || (),
        |()| {
            diagnose(black_box(&base), black_box(&changes), &check, RETRY_BUDGET)
                .map_err(|err| err.to_string())
        },
    )
}

// --- Bounded diagnosis -----------------------------------------------------

fn file_path(index: usize) -> String {
    format!("src/mod_{:02}/file_{index:05}.dat", index % 100)
}

/// Deterministic 1 KiB content; revision 0 is the base.
fn file_content(index: usize, revision: usize) -> Vec<u8> {
    let seed = index
        .wrapping_mul(31)
        .wrapping_add(revision.wrapping_mul(17));
    (0..FILE_BYTES)
        .map(|offset| u8::try_from(seed.wrapping_add(offset) % 251).unwrap_or(0))
        .collect()
}

fn build_snapshot(files: usize) -> Snapshot {
    Snapshot::new((0..files).map(|index| (file_path(index), file_content(index, 0))))
}

/// Workspace `i` rewrites files `i*edits .. (i+1)*edits` at revision `i+1`.
fn build_workspaces(base: &Snapshot, count: usize, edits: usize) -> Vec<Workspace> {
    (0..count)
        .map(|contributor| {
            let mut ws = base.fork(format!("agent-{contributor:02}"));
            for edit in 0..edits {
                let index = contributor * edits + edit;
                ws.write(file_path(index), file_content(index, contributor + 1));
            }
            ws
        })
        .collect()
}

fn bounded_diagnosis() -> Result<Stats, String> {
    let base = build_snapshot(BOUNDED_FILES);
    let changes: Vec<Change> = build_workspaces(&base, BOUNDED_CHANGES, 1)
        .iter()
        .map(Workspace::change)
        .collect();
    let watched: Vec<(String, Vec<u8>)> = (0..2)
        .map(|index| (file_path(index), file_content(index, 0)))
        .collect();
    let check = Check::new("agents-00-01-interact", move |view| {
        if watched
            .iter()
            .all(|(path, original)| view.read(path) != Some(original.as_slice()))
        {
            Err("files 0 and 1 changed together".into())
        } else {
            Ok(())
        }
    });

    let diagnosis = diagnose(&base, &changes, &check, BOUNDED_BUDGET)
        .map_err(|err| format!("bounded diagnosis failed: {err}"))?;
    if diagnosis.complete
        || diagnosis.evaluated != BOUNDED_BUDGET
        || diagnosis.checks_run != BOUNDED_BUDGET
        || diagnosis.untested != Some(960)
    {
        return Err(format!(
            "expected {BOUNDED_BUDGET} checks and 960 unknown outcomes, got {} and {:?}",
            diagnosis.checks_run, diagnosis.untested
        ));
    }
    // A partial search may not have reached the pair. If it claims a
    // minimal failure, validate it against the known fixture.
    if !diagnosis.minimal_failing.is_empty()
        && diagnosis.minimal_failing != [["agent-00", "agent-01"]]
    {
        return Err(format!(
            "wrong failure in bounded diagnosis: {:?}",
            diagnosis.minimal_failing
        ));
    }
    println!(
        "bounded diagnosis: incomplete as expected, {} minimal failing set(s) reported",
        diagnosis.minimal_failing.len()
    );

    measure(
        format!("diagnose: 1k files, 10x1 edits, budget {BOUNDED_BUDGET}"),
        BOUNDED_WARMUP,
        BOUNDED_ITERS,
        || (),
        |()| {
            diagnose(
                black_box(&base),
                black_box(&changes),
                &check,
                BOUNDED_BUDGET,
            )
            .map_err(|err| err.to_string())
        },
    )
}

fn conflict_diagnosis(rename: bool) -> Result<Stats, String> {
    let base = Snapshot::new([("shared", "original"), ("notes", "docs")]);
    let mut changes = Vec::new();
    for i in 0..20 {
        let mut work = base.fork(format!("agent-{i:02}"));
        if i < 2 {
            work.write("shared", format!("version {i}"));
        } else if rename && i == 2 {
            work.rename("notes", "docs").map_err(|e| e.to_string())?;
        } else {
            work.write(format!("file-{i}"), "edited");
        }
        changes.push(work.change());
    }
    let check = Check::new("probe", |_| Ok(()));
    let run =
        || diagnose(black_box(&base), black_box(&changes), &check, 2).map_err(|e| e.to_string());
    let report = run()?;
    let unknown = if rename {
        (1 << 20) - 2
    } else {
        3 * (1 << 18) - 1
    };
    if report.evaluated != 2 || report.checks_run != 1 || report.untested != Some(unknown) {
        return Err("incorrect two-selection conflict coverage".into());
    }
    measure(
        format!("diagnose: 20 changes, conflict, budget 2, rename={rename}"),
        BOUNDED_WARMUP,
        BOUNDED_ITERS,
        || (),
        |()| run(),
    )
}

// --- Accepted path ---------------------------------------------------------

fn full_scan_check() -> Check {
    Check::new("every-file-1kib", |view| {
        for path in view.paths() {
            let len = view.read(path).map_or(0, <[u8]>::len);
            if len != FILE_BYTES {
                return Err(format!("{path} has {len} bytes"));
            }
        }
        Ok(())
    })
}

fn accepted_path() -> Result<Vec<Stats>, String> {
    let label = "10k files, 10x50 edits";
    let base = build_snapshot(ACCEPT_FILES);
    let workspaces = build_workspaces(&base, ACCEPT_CHANGES, ACCEPT_EDITS);
    let changes: Vec<Change> = workspaces.iter().map(Workspace::change).collect();
    let check = full_scan_check();
    let checks = [&check];

    // Validate once, untimed.
    let candidate = compose(&base, &changes).map_err(|err| format!("{label}: {err}"))?;
    let accepted = candidate
        .check(&checks)
        .accept()
        .ok_or_else(|| format!("{label}: candidate was rejected"))?;
    let last = ACCEPT_CHANGES * ACCEPT_EDITS - 1;
    if accepted.len() != ACCEPT_FILES
        || accepted.read(&file_path(0)) != Some(file_content(0, 1).as_slice())
        || accepted.read(&file_path(last)) != Some(file_content(last, ACCEPT_CHANGES).as_slice())
        || accepted.read(&file_path(last + 1)) != Some(file_content(last + 1, 0).as_slice())
    {
        return Err(format!("{label}: accepted snapshot has wrong content"));
    }
    drop(accepted);

    let freeze = measure(
        format!("freeze: {label} (10 x Workspace::change)"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || (),
        |()| {
            Ok(black_box(&workspaces)
                .iter()
                .map(Workspace::change)
                .collect::<Vec<_>>())
        },
    )?;
    let composed = measure(
        format!("compose: {label}"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || (),
        |()| compose(black_box(&base), black_box(&changes)).map_err(|err| err.to_string()),
    )?;
    let checked = measure(
        format!("check: {label}, file lengths"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || (),
        |()| {
            let checked = black_box(&candidate).check(&checks);
            if checked.verdict().passed() {
                Ok(checked)
            } else {
                Err("check failed".to_string())
            }
        },
    )?;
    let accept = measure(
        format!("accept: {label} (materialize only)"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || candidate.check(&checks),
        |checked| checked.accept().ok_or_else(|| "rejected".to_string()),
    )?;
    let end_to_end = measure(
        format!("compose+check+accept: {label}"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || (),
        |()| {
            let candidate =
                compose(black_box(&base), black_box(&changes)).map_err(|err| err.to_string())?;
            candidate
                .check(&checks)
                .accept()
                .ok_or_else(|| "rejected".to_string())
        },
    )?;
    let from_workspaces = measure(
        format!("freeze+compose+check+accept: {label}"),
        ACCEPT_WARMUP,
        ACCEPT_ITERS,
        || (),
        |()| {
            let frozen: Vec<_> = black_box(&workspaces)
                .iter()
                .map(Workspace::change)
                .collect();
            let candidate = compose(black_box(&base), &frozen).map_err(|err| err.to_string())?;
            candidate
                .check(&checks)
                .accept()
                .ok_or_else(|| "rejected".to_string())
        },
    )?;
    Ok(vec![
        freeze,
        composed,
        checked,
        accept,
        end_to_end,
        from_workspaces,
    ])
}

// --- Report ----------------------------------------------------------------

fn ms(duration: Duration) -> String {
    format!("{:.3}", duration.as_secs_f64() * 1000.0)
}

fn print_report(rows: &[Stats]) {
    println!("Litze verification cost (unscored, wall clock, ms)");
    println!(
        "{:<56} {:>5} {:>9} {:>9} {:>9} {:>9}",
        "operation", "iters", "p50", "p95", "p99", "max"
    );
    for row in rows {
        println!(
            "{:<56} {:>5} {:>9} {:>9} {:>9} {:>9}",
            row.label,
            row.iters,
            ms(row.p50),
            ms(row.p95),
            ms(row.p99),
            ms(row.max)
        );
    }
}
