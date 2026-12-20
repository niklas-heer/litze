//! Performance evaluation for Litze.
//!
//! Measures two workloads and scores them out of 30 points:
//! 1. Composition latency (15 points): p95 of `litze::compose` over repeated
//!    runs of 10 independent changes (1 edit and 50 edits each) against 1,000
//!    and 10,000 base files, excluding setup and materialization.
//! 2. Retained memory growth (15 points): resident anonymous memory growth of
//!    100 single-file workspace changes on 1,000 1 KiB files compared against
//!    100 naive full copies, measured in isolated subprocesses on Linux via
//!    `/proc/self/smaps_rollup` (falling back to `/proc/self/status`).

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::hint::black_box;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use litze::{Change, Snapshot, View, Workspace, compose};

const FILE_BYTES: usize = 1024;
const COMPOSITION_CHANGES: usize = 10;
const WARMUP_ITERS: usize = 50;
const MEASURE_ITERS: usize = 500;

const MEMORY_BASE_FILES: usize = 1000;
const MEMORY_COPIES: usize = 100;

const STRONG_LATENCY_POINTS: u8 = 15;
const MODERATE_LATENCY_POINTS: u8 = 10;
const STRONG_MEMORY_POINTS: u8 = 15;
const MODERATE_MEMORY_POINTS: u8 = 10;

/// Memory threshold numerators over 100 (5% strong, 15% moderate).
const STRONG_MEMORY_PCT: u128 = 5;
const MODERATE_MEMORY_PCT: u128 = 15;

#[derive(Clone, Copy)]
struct LatencySpec {
    label: &'static str,
    base_files: usize,
    edits_per_change: usize,
    strong_limit: Duration,
    moderate_limit: Duration,
}

struct LatencyResult {
    spec: LatencySpec,
    p50: Duration,
    p95: Duration,
    p99: Duration,
    max: Duration,
}

struct MemorySample {
    metric: String,
    before_kib: u64,
    after_kib: u64,
    delta_kib: u64,
}

enum MemoryOutcome {
    Measured {
        litze: MemorySample,
        naive: MemorySample,
        ratio_bps: u64,
        points: u8,
    },
    Unmeasured {
        reason: String,
    },
}

const LATENCY_SPECS: [LatencySpec; 4] = [
    LatencySpec {
        label: "1k files, 10x1 edits",
        base_files: 1000,
        edits_per_change: 1,
        strong_limit: Duration::from_millis(1),
        moderate_limit: Duration::from_millis(5),
    },
    LatencySpec {
        label: "1k files, 10x50 edits",
        base_files: 1000,
        edits_per_change: 50,
        strong_limit: Duration::from_millis(1),
        moderate_limit: Duration::from_millis(5),
    },
    LatencySpec {
        label: "10k files, 10x1 edits",
        base_files: 10_000,
        edits_per_change: 1,
        strong_limit: Duration::from_millis(10),
        moderate_limit: Duration::from_millis(50),
    },
    LatencySpec {
        label: "10k files, 10x50 edits",
        base_files: 10_000,
        edits_per_change: 50,
        strong_limit: Duration::from_millis(10),
        moderate_limit: Duration::from_millis(50),
    },
];

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => match run_evaluation() {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("score failed: {err}");
                ExitCode::FAILURE
            }
        },
        ["--memory-worker", kind] => match run_memory_worker(kind) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("memory worker failed: {err}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!("unexpected arguments: {}", other.join(" "));
            ExitCode::from(2)
        }
    }
}

fn file_path(index: usize) -> String {
    format!("src/mod_{:02}/file_{index:05}.dat", index % 100)
}

fn file_content(index: usize, revision: u8) -> Vec<u8> {
    let mut bytes = vec![0_u8; FILE_BYTES];
    let seed = u8::try_from(index % 251).unwrap_or(1);
    for (offset, slot) in bytes.iter_mut().enumerate() {
        let pos = u8::try_from(offset % 251).unwrap_or(0);
        *slot = seed
            .wrapping_mul(31)
            .wrapping_add(pos)
            .wrapping_add(revision.wrapping_mul(17))
            .wrapping_add(1);
    }
    bytes
}

fn build_snapshot(file_count: usize) -> Snapshot {
    Snapshot::new((0..file_count).map(|index| (file_path(index), file_content(index, 0))))
}

fn build_changes(base: &Snapshot, change_count: usize, edits_per_change: usize) -> Vec<Change> {
    let mut changes = Vec::with_capacity(change_count);
    for contributor in 0..change_count {
        let mut ws = base.fork(format!("agent-{contributor:02}"));
        let revision = u8::try_from(contributor + 1).unwrap_or(1);
        for edit in 0..edits_per_change {
            let file_index = contributor * edits_per_change + edit;
            ws.write(file_path(file_index), file_content(file_index, revision));
        }
        changes.push(ws.change());
    }
    changes
}

fn percentile(sorted: &[Duration], num: usize, den: usize) -> Result<Duration, String> {
    if sorted.is_empty() {
        return Err("cannot compute percentile of empty sample set".to_string());
    }
    let rank = (sorted.len() * num).div_ceil(den);
    let idx = rank.saturating_sub(1).min(sorted.len().saturating_sub(1));
    sorted
        .get(idx)
        .copied()
        .ok_or_else(|| "percentile index out of range".to_string())
}

fn measure_latency(spec: LatencySpec) -> Result<LatencyResult, String> {
    let base = build_snapshot(spec.base_files);
    let changes = build_changes(&base, COMPOSITION_CHANGES, spec.edits_per_change);
    let expected_edits = COMPOSITION_CHANGES * spec.edits_per_change;

    // Sanity check one composition outside the timed region without materializing.
    let probe = compose(&base, &changes)
        .map_err(|err| format!("{}: probe compose failed: {err}", spec.label))?;
    if probe.edits().count() != expected_edits {
        return Err(format!(
            "{}: expected {expected_edits} edits, got {}",
            spec.label,
            probe.edits().count()
        ));
    }
    let probe_path = file_path(0);
    if probe.read(&probe_path) != Some(file_content(0, 1).as_slice()) {
        return Err(format!("{}: probe read mismatch", spec.label));
    }
    drop(probe);

    for _ in 0..WARMUP_ITERS {
        let candidate = compose(black_box(&base), black_box(&changes))
            .map_err(|err| format!("{}: warmup compose failed: {err}", spec.label))?;
        drop(black_box(candidate));
    }

    let mut samples = Vec::with_capacity(MEASURE_ITERS);
    for _ in 0..MEASURE_ITERS {
        let start = Instant::now();
        let candidate = compose(black_box(&base), black_box(&changes))
            .map_err(|err| format!("{}: timed compose failed: {err}", spec.label))?;
        let elapsed = start.elapsed();
        drop(black_box(candidate));
        samples.push(elapsed);
    }

    samples.sort_unstable();
    let max = samples
        .last()
        .copied()
        .ok_or_else(|| "empty latency samples".to_string())?;

    Ok(LatencyResult {
        spec,
        p50: percentile(&samples, 50, 100)?,
        p95: percentile(&samples, 95, 100)?,
        p99: percentile(&samples, 99, 100)?,
        max,
    })
}

fn score_latency(results: &[LatencyResult]) -> u8 {
    if results.iter().all(|r| r.p95 < r.spec.strong_limit) {
        STRONG_LATENCY_POINTS
    } else if results.iter().all(|r| r.p95 < r.spec.moderate_limit) {
        MODERATE_LATENCY_POINTS
    } else {
        0
    }
}

fn run_memory_worker(kind: &str) -> Result<String, String> {
    let Some((metric, _)) = read_process_memory_kib() else {
        return Ok("unmeasured=unsupported platform or /proc unavailable".to_string());
    };

    let (before_kib, after_kib) = match kind {
        "litze" => measure_litze_memory(&metric)?,
        "naive" => measure_naive_memory(&metric)?,
        other => return Err(format!("unknown memory worker kind: {other}")),
    };

    let delta_kib = after_kib.saturating_sub(before_kib);
    Ok(format!(
        "metric={metric} before_kib={before_kib} after_kib={after_kib} delta_kib={delta_kib}"
    ))
}

fn measure_litze_memory(expected_metric: &str) -> Result<(u64, u64), String> {
    let base = build_snapshot(MEMORY_BASE_FILES);
    let before = read_named_memory_kib(expected_metric)?;

    let mut retained: Vec<(Workspace, Change)> = Vec::with_capacity(MEMORY_COPIES);
    for idx in 0..MEMORY_COPIES {
        let mut ws = base.fork(format!("ws-{idx:03}"));
        let revision = u8::try_from(idx + 1).unwrap_or(1);
        ws.write(file_path(idx), file_content(idx, revision));
        let change = ws.change();
        retained.push((ws, change));
    }

    let after = read_named_memory_kib(expected_metric)?;
    black_box((&base, &retained));

    if base.len() != MEMORY_BASE_FILES || retained.len() != MEMORY_COPIES {
        return Err("litze memory workload size mismatch".to_string());
    }
    if retained
        .iter()
        .any(|(ws, _)| !ws.base().shares_storage_with(&base))
    {
        return Err("litze workspace did not share base storage".to_string());
    }
    Ok((before, after))
}

fn measure_naive_memory(expected_metric: &str) -> Result<(u64, u64), String> {
    let base: BTreeMap<String, Vec<u8>> = (0..MEMORY_BASE_FILES)
        .map(|index| (file_path(index), file_content(index, 0)))
        .collect();
    let before = read_named_memory_kib(expected_metric)?;

    let mut copies: Vec<BTreeMap<String, Vec<u8>>> = Vec::with_capacity(MEMORY_COPIES);
    for idx in 0..MEMORY_COPIES {
        let mut copy = base.clone();
        let revision = u8::try_from(idx + 1).unwrap_or(1);
        copy.insert(file_path(idx), file_content(idx, revision));
        copies.push(copy);
    }

    let after = read_named_memory_kib(expected_metric)?;
    black_box((&base, &copies));

    if base.len() != MEMORY_BASE_FILES || copies.len() != MEMORY_COPIES {
        return Err("naive memory workload size mismatch".to_string());
    }
    Ok((before, after))
}

fn run_memory_benchmark() -> Result<MemoryOutcome, String> {
    let exe = env::current_exe().map_err(|err| format!("locate current executable: {err}"))?;
    let Some(litze) = invoke_memory_worker(&exe, "litze")? else {
        return Ok(MemoryOutcome::Unmeasured {
            reason: "Linux /proc memory metrics are not available on this platform".to_string(),
        });
    };
    let Some(naive) = invoke_memory_worker(&exe, "naive")? else {
        return Ok(MemoryOutcome::Unmeasured {
            reason: "Linux /proc memory metrics are not available on this platform".to_string(),
        });
    };

    if litze.metric != naive.metric {
        return Ok(MemoryOutcome::Unmeasured {
            reason: format!(
                "worker metrics differed ({} vs {})",
                litze.metric, naive.metric
            ),
        });
    }
    if naive.delta_kib == 0 {
        return Ok(MemoryOutcome::Unmeasured {
            reason: "naive baseline reported 0 KiB growth; ratio is undefined".to_string(),
        });
    }

    let litze_kib = u128::from(litze.delta_kib);
    let naive_kib = u128::from(naive.delta_kib);
    let ratio_bps_u128 = (litze_kib * 10_000 + naive_kib / 2) / naive_kib;
    let ratio_bps = u64::try_from(ratio_bps_u128).unwrap_or(u64::MAX);
    let points = if litze_kib * 100 <= naive_kib * STRONG_MEMORY_PCT {
        STRONG_MEMORY_POINTS
    } else if litze_kib * 100 <= naive_kib * MODERATE_MEMORY_PCT {
        MODERATE_MEMORY_POINTS
    } else {
        0
    };

    Ok(MemoryOutcome::Measured {
        litze,
        naive,
        ratio_bps,
        points,
    })
}

fn invoke_memory_worker(exe: &std::path::Path, kind: &str) -> Result<Option<MemorySample>, String> {
    let output = Command::new(exe)
        .args(["--memory-worker", kind])
        .output()
        .map_err(|err| format!("spawn memory worker ({kind}): {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "memory worker ({kind}) exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8(output.stdout)
        .map_err(|err| format!("non-UTF-8 memory worker output ({kind}): {err}"))?;
    let line = stdout.trim();
    if line.starts_with("unmeasured=") {
        return Ok(None);
    }

    parse_memory_worker_line(line).map(Some)
}

fn parse_memory_worker_line(line: &str) -> Result<MemorySample, String> {
    let mut metric = None;
    let mut before_kib = None;
    let mut after_kib = None;
    let mut delta_kib = None;

    for token in line.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "metric" => metric = Some(value.to_string()),
            "before_kib" => before_kib = value.parse::<u64>().ok(),
            "after_kib" => after_kib = value.parse::<u64>().ok(),
            "delta_kib" => delta_kib = value.parse::<u64>().ok(),
            _ => {}
        }
    }

    Ok(MemorySample {
        metric: metric.ok_or_else(|| format!("missing metric in worker output: {line}"))?,
        before_kib: before_kib
            .ok_or_else(|| format!("missing before_kib in worker output: {line}"))?,
        after_kib: after_kib
            .ok_or_else(|| format!("missing after_kib in worker output: {line}"))?,
        delta_kib: delta_kib
            .ok_or_else(|| format!("missing delta_kib in worker output: {line}"))?,
    })
}

#[cfg(target_os = "linux")]
fn read_process_memory_kib() -> Option<(String, u64)> {
    if let Ok(text) = std::fs::read_to_string("/proc/self/smaps_rollup") {
        if let Some(kib) = parse_proc_kib(&text, "Anonymous:") {
            return Some(("/proc/self/smaps_rollup:Anonymous".to_string(), kib));
        }
        if let Some(kib) = parse_proc_kib(&text, "Private_Dirty:") {
            return Some(("/proc/self/smaps_rollup:Private_Dirty".to_string(), kib));
        }
    }

    if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
        if let Some(kib) = parse_proc_kib(&text, "RssAnon:") {
            return Some(("/proc/self/status:RssAnon".to_string(), kib));
        }
        if let Some(kib) = parse_proc_kib(&text, "VmRSS:") {
            return Some(("/proc/self/status:VmRSS".to_string(), kib));
        }
    }

    None
}

#[cfg(not(target_os = "linux"))]
fn read_process_memory_kib() -> Option<(String, u64)> {
    None
}

#[cfg(target_os = "linux")]
fn read_named_memory_kib(metric: &str) -> Result<u64, String> {
    let Some((path, field)) = metric.split_once(':') else {
        return Err(format!("invalid metric identifier: {metric}"));
    };
    let text = std::fs::read_to_string(path).map_err(|err| format!("read {path}: {err}"))?;
    let label = format!("{field}:");
    parse_proc_kib(&text, &label).ok_or_else(|| format!("field {label} not found in {path}"))
}

#[cfg(not(target_os = "linux"))]
fn read_named_memory_kib(_metric: &str) -> Result<u64, String> {
    Err("memory metrics are unsupported on this platform".to_string())
}

#[cfg(target_os = "linux")]
fn parse_proc_kib(text: &str, field_prefix: &str) -> Option<u64> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(field_prefix) else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let value = parts.next()?.parse::<u64>().ok()?;
        let unit = parts.next()?;
        if unit.eq_ignore_ascii_case("kB") {
            return Some(value);
        }
    }
    None
}

fn format_ms(duration: Duration) -> String {
    format!("{:.4} ms", duration.as_secs_f64() * 1000.0)
}

fn format_bps_percent(bps: u64) -> String {
    format!("{}.{:02}%", bps / 100, bps % 100)
}

fn run_evaluation() -> Result<String, String> {
    let mut latency_results = Vec::with_capacity(LATENCY_SPECS.len());
    for spec in LATENCY_SPECS {
        latency_results.push(measure_latency(spec)?);
    }
    let latency_points = score_latency(&latency_results);
    let memory_outcome = run_memory_benchmark()?;

    let mut out = String::new();
    let profile = if cfg!(debug_assertions) {
        "debug (run with --release for official scores)"
    } else {
        "release"
    };
    let _ = writeln!(out, "Litze performance evaluation");
    let _ = writeln!(
        out,
        "Environment: {} / {}, profile: {profile}",
        env::consts::OS,
        env::consts::ARCH
    );
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "1. Composition latency ({MEASURE_ITERS} measured runs after {WARMUP_ITERS} warmups; setup and materialization excluded)"
    );
    let _ = writeln!(
        out,
        "   {:<24} {:>11} {:>11} {:>11} {:>11}  targets (strong / mid)",
        "Scenario", "p50", "p95", "p99", "max"
    );
    for result in &latency_results {
        let _ = writeln!(
            out,
            "   {:<24} {:>11} {:>11} {:>11} {:>11}  <{} ms / <{} ms",
            result.spec.label,
            format_ms(result.p50),
            format_ms(result.p95),
            format_ms(result.p99),
            format_ms(result.max),
            result.spec.strong_limit.as_millis(),
            result.spec.moderate_limit.as_millis(),
        );
    }
    let _ = writeln!(
        out,
        "   Latency score: {latency_points}/{STRONG_LATENCY_POINTS}"
    );
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "2. Retained memory growth ({MEMORY_COPIES} single-file changes on {MEMORY_BASE_FILES} x {FILE_BYTES} B files vs {MEMORY_COPIES} naive copies)"
    );
    match &memory_outcome {
        MemoryOutcome::Measured {
            litze,
            naive,
            ratio_bps,
            points,
        } => {
            let _ = writeln!(out, "   Metric: {}", litze.metric);
            let _ = writeln!(
                out,
                "   Litze retained (100 workspaces + changes): before={} KiB, after={} KiB, growth={} KiB",
                litze.before_kib, litze.after_kib, litze.delta_kib
            );
            let _ = writeln!(
                out,
                "   Naive copies (100 full BTreeMap copies):   before={} KiB, after={} KiB, growth={} KiB",
                naive.before_kib, naive.after_kib, naive.delta_kib
            );
            let _ = writeln!(
                out,
                "   Growth ratio: {} (strong <=5.00%, mid <=15.00%)",
                format_bps_percent(*ratio_bps)
            );
            let _ = writeln!(out, "   Memory score: {points}/{STRONG_MEMORY_POINTS}");
            let _ = writeln!(out);
            let total = u16::from(latency_points) + u16::from(*points);
            let max_total = u16::from(STRONG_LATENCY_POINTS) + u16::from(STRONG_MEMORY_POINTS);
            let _ = writeln!(out, "Total performance score: {total}/{max_total}");
        }
        MemoryOutcome::Unmeasured { reason } => {
            let _ = writeln!(out, "   Memory: unmeasured ({reason})");
            let _ = writeln!(out, "   Memory score: unmeasured");
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "Total performance score: {latency_points}/30 measured (memory unmeasured)"
            );
        }
    }

    Ok(out)
}
