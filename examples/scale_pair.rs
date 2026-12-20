//! Diagnose three real source changes to Litze with a real `cargo test` check.
//!
//! Run on Linux with `cargo run --locked --release --example scale_pair`.
//!
//! The example extracts the tracked sources of Litze at a pinned commit into
//! a fresh private directory under `scratch/` with `git archive` and `tar`,
//! snapshots them, and drafts three changes:
//!
//! - `a-deadline` raises `DEADLINE_SECS` in `src/cli/checks.rs` from 6 to 8.
//! - `b-demo-values` changes the demo base from 2x2 to 1x1 and the agents'
//!   raised values from 3x3 to 4x2 in `src/cli/demo.rs`.
//! - `c-help-wording` rewords one line of the CLI help in `src/cli/mod.rs`.
//!
//! The check copies each selection's changed files into the extracted
//! project (reverting omitted drafts) and runs one named CLI test with
//! `cargo test --locked --offline`. The test passes unless A and B are both
//! present: then 4x2 fits the 8-second deadline and the test's
//! `minimal_failing` assertion fails. Every other outcome (build errors,
//! other failures, a missing test) invalidates the run.
//!
//! One warmup and five timed diagnoses run with budget 8 and a shared
//! incremental target directory. Each sample reports wall time, CPU time of
//! this process and its waited children, and the `cargo test` calls made.
//! The result is one JSON document. Exit codes: 0 within thresholds, 1 for an
//! invalid or incorrect run, 2 when a p95 exceeds a threshold.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use litze::diagnosis::{Diagnosis, Status, diagnose};
use litze::{Change, Check, Snapshot, View};
use serde_json::{Value, json};

const COMMIT: &str = "16613f57c418e63cfffe94f3e173f4e7cc837949";
const TEST: &str = "full_diagnosis_isolates_the_interacting_pair";
const BUDGET: usize = 8;
const WARMUPS: usize = 1;
const SAMPLES: usize = 5;
const WALL_LIMIT_NS: u128 = 30_000_000_000;
const CPU_LIMIT_NS: u128 = 60_000_000_000;
const FAIL_REASON: &str = "minimal_failing was [] instead of [[agent-a, agent-b]]";
const EXPECTED_PANIC: &str =
    "assertion `left == right` failed\n  left: []\n right: [[\"agent-a\", \"agent-b\"]]\n";
const A: &str = "a-deadline";
const B: &str = "b-demo-values";
const C: &str = "c-help-wording";

/// One guarded substitution: `from` must occur exactly once.
struct Sub {
    path: &'static str,
    from: &'static str,
    to: &'static str,
}

const DRAFTS: [(&str, &[Sub]); 3] = [
    (
        A,
        &[Sub {
            path: "src/cli/checks.rs",
            from: "pub const DEADLINE_SECS: u64 = 6;",
            to: "pub const DEADLINE_SECS: u64 = 8;",
        }],
    ),
    (
        B,
        &[
            Sub {
                path: "src/cli/demo.rs",
                from: r#"(RETRY.to_string(), "attempts = 2\n".to_string()),"#,
                to: r#"(RETRY.to_string(), "attempts = 1\n".to_string()),"#,
            },
            Sub {
                path: "src/cli/demo.rs",
                from: r#"(HTTP.to_string(), "timeout_secs = 2\n".to_string()),"#,
                to: r#"(HTTP.to_string(), "timeout_secs = 1\n".to_string()),"#,
            },
            Sub {
                path: "src/cli/demo.rs",
                from: r#"edits: vec![write(RETRY, "attempts = 3\n")],"#,
                to: r#"edits: vec![write(RETRY, "attempts = 4\n")],"#,
            },
            Sub {
                path: "src/cli/demo.rs",
                from: r#"edits: vec![write(HTTP, "timeout_secs = 3\n")],"#,
                to: r#"edits: vec![write(HTTP, "timeout_secs = 2\n")],"#,
            },
        ],
    ),
    (
        C,
        &[Sub {
            path: "src/cli/mod.rs",
            from: "  help                             Show this help\n",
            to: "  help                             Show this help text\n",
        }],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Pass,
    ExpectedFail,
}

/// Removes the private directory when dropped, on success and on error.
struct Private(PathBuf);

impl Drop for Private {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Shared state of the check across calls.
struct Ctx {
    project: PathBuf,
    target: PathBuf,
    tmp: PathBuf,
    /// Per draft: its name and the final bytes of each path it edits.
    drafts: Vec<(String, Files)>,
    calls: AtomicUsize,
    log: Mutex<Vec<(Vec<String>, Outcome)>>,
    invalid: Mutex<Vec<String>>,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("scale_pair: {err}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    if cfg!(debug_assertions) || std::env::args_os().len() != 1 {
        return Err("use --release with no arguments".into());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let clk_tck = clock_ticks()?;
    let private = make_private(&root)?;
    let project = private.0.join("project");
    for dir in [&project, &private.0.join("tmp")] {
        fs::create_dir(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    extract(&root, &project)?;
    let base = Snapshot::new(read_tree(&project)?);
    let (changes, files): (Vec<Change>, Vec<_>) = drafts(&base)?.into_iter().unzip();
    let ctx = Arc::new(Ctx {
        project,
        target: private.0.join("target"),
        tmp: private.0.join("tmp"),
        drafts: changes
            .iter()
            .map(|c| c.name().to_owned())
            .zip(files)
            .collect(),
        calls: AtomicUsize::new(0),
        log: Mutex::new(Vec::new()),
        invalid: Mutex::new(Vec::new()),
    });
    let check = project_check(Arc::clone(&ctx));

    let mut samples = Vec::new();
    let mut wall = Vec::new();
    let mut cpu = Vec::new();
    for round in 0..WARMUPS + SAMPLES {
        let cpu0 = cpu_ticks()?;
        let start = Instant::now();
        let report = diagnose(&base, &changes, &check, BUDGET).map_err(|e| e.to_string())?;
        let wall_ns = start.elapsed().as_nanos();
        let cpu_ns = u128::from(
            cpu_ticks()?
                .checked_sub(cpu0)
                .ok_or("CPU clock moved backwards")?,
        ) * 1_000_000_000
            / u128::from(clk_tck);
        let calls = ctx.calls.swap(0, Ordering::SeqCst);
        let log = std::mem::take(&mut *lock(&ctx.log));
        let invalid = std::mem::take(&mut *lock(&ctx.invalid));
        if let Err(err) = validate(&report, calls, &log, &invalid) {
            let doc = json!({ "status": "invalid", "round": round, "error": err });
            println!("{doc}");
            return Ok(ExitCode::from(1));
        }
        if round >= WARMUPS {
            wall.push(wall_ns);
            cpu.push(cpu_ns);
            samples.push(json!({
                "wall_ns": wall_ns,
                "cpu_ns": cpu_ns,
                "cargo_test_calls": calls,
                "outcomes": log.iter().map(|(sel, o)| json!({
                    "changes": sel,
                    "outcome": if *o == Outcome::Pass { "pass" } else { "expected-fail" },
                })).collect::<Vec<_>>(),
            }));
        }
    }
    wall.sort_unstable();
    cpu.sort_unstable();
    let wall_p95 = nearest_rank(&wall, 95).unwrap_or(u128::MAX);
    let cpu_p95 = nearest_rank(&cpu, 95).unwrap_or(u128::MAX);
    let within = wall_p95 <= WALL_LIMIT_NS && cpu_p95 <= CPU_LIMIT_NS;
    let doc = json!({
        "status": "valid",
        "passed": within,
        "tree_id": base.tree_id().to_string(),
        "files": base.len(),
        "commit": COMMIT,
        "test": TEST,
        "budget": BUDGET,
        "warmups": WARMUPS,
        "clk_tck": clk_tck,
        "samples": samples,
        "summary": {
            "wall_ns": summary(&wall),
            "cpu_ns": summary(&cpu),
        },
        "thresholds": {
            "wall_p95_ns": WALL_LIMIT_NS,
            "cpu_p95_ns": CPU_LIMIT_NS,
            "within": within,
        },
    });
    println!("{doc}");
    drop(private);
    Ok(if within {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn project_check(ctx: Arc<Ctx>) -> Check {
    Check::new("agent-cli-pair", move |view| match evaluate(&ctx, view) {
        Ok(Outcome::Pass) => Ok(()),
        Ok(Outcome::ExpectedFail) => Err(FAIL_REASON.to_owned()),
        Err(err) => {
            lock(&ctx.invalid).push(err.clone());
            Err(format!("invalid: {err}"))
        }
    })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn make_private(root: &Path) -> Result<Private, String> {
    let scratch = root.join("scratch");
    fs::create_dir_all(&scratch).map_err(|e| format!("create scratch: {e}"))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let dir = scratch.join(format!("scale-pair-{}-{nanos}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(Private(dir))
}

fn extract(root: &Path, project: &Path) -> Result<(), String> {
    let verify = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{COMMIT}^{{commit}}"),
        ])
        .output()
        .map_err(|e| format!("git rev-parse: {e}"))?;
    if !verify.status.success() || String::from_utf8_lossy(&verify.stdout).trim() != COMMIT {
        return Err(format!("commit {COMMIT} is not available"));
    }
    let mut git = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["archive", "--format=tar", COMMIT])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git archive: {e}"))?;
    let pipe = git.stdout.take().ok_or("git archive has no stdout")?;
    let tar = Command::new("tar")
        .args(["-x", "-f", "-", "-C"])
        .arg(project)
        .stdin(Stdio::from(pipe))
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    let archived = git.wait().map_err(|e| format!("git archive: {e}"))?;
    if archived.success() && tar.success() {
        Ok(())
    } else {
        Err(format!("extraction failed: git {archived}, tar {tar}"))
    }
}

fn read_tree(root: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let kind = fs::symlink_metadata(&path)
                .map_err(|e| e.to_string())?
                .file_type();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                let rel = path.strip_prefix(root).map_err(|e| e.to_string())?;
                let rel = rel.to_str().ok_or("non-UTF-8 path")?.to_owned();
                files.push((rel, fs::read(&path).map_err(|e| e.to_string())?));
            } else {
                return Err(format!("unsupported file type at {}", path.display()));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Applies `from` -> `to` when `from` occurs exactly once.
fn substitute(text: &str, sub: &Sub) -> Result<String, String> {
    let count = text.matches(sub.from).count();
    if count != 1 {
        return Err(format!("{}: {:?} occurs {count} times", sub.path, sub.from));
    }
    Ok(text.replacen(sub.from, sub.to, 1))
}

/// The final bytes of every path a draft edits.
type Files = Vec<(String, Vec<u8>)>;
/// Each draft as a change and its files.
type Draft = (Change, Files);

fn drafts(base: &Snapshot) -> Result<Vec<Draft>, String> {
    let mut seen = BTreeSet::new();
    let mut changes = Vec::new();
    for (name, subs) in DRAFTS {
        let mut ws = base.fork(name);
        for sub in subs {
            let text = ws
                .read_str(sub.path)
                .ok_or(format!("missing {}", sub.path))?;
            let next = substitute(text, sub)?;
            ws.write(sub.path, next);
        }
        let change = ws.change();
        let mut files = Vec::new();
        for (path, _) in change.edits() {
            if !seen.insert(path.to_owned()) {
                return Err(format!("drafts overlap at {path}"));
            }
            let bytes = ws.read(path).ok_or(format!("draft lacks {path}"))?;
            files.push((path.to_owned(), bytes.to_vec()));
        }
        changes.push((change, files));
    }
    Ok(changes)
}

/// Stages `view` into the project, runs the test and classifies the result.
fn evaluate(ctx: &Ctx, view: &dyn View) -> Result<Outcome, String> {
    let mut selection = Vec::new();
    for (name, files) in &ctx.drafts {
        let mut hits = 0;
        for (path, draft) in files {
            let want = view.read(path).ok_or(format!("view lacks {path}"))?;
            if want == draft.as_slice() {
                hits += 1;
            }
            let dest = ctx.project.join(path);
            let have = fs::read(&dest).map_err(|e| format!("read {path}: {e}"))?;
            if have != want {
                fs::write(&dest, want).map_err(|e| format!("write {path}: {e}"))?;
            }
        }
        match hits {
            0 => {}
            n if n == files.len() => selection.push(name.clone()),
            _ => return Err(format!("view holds part of {name}")),
        }
    }
    ctx.calls.fetch_add(1, Ordering::SeqCst);
    let out = Command::new("cargo")
        .current_dir(&ctx.project)
        .env("CARGO_TARGET_DIR", &ctx.target)
        .env("CARGO_INCREMENTAL", "1")
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
        .env("TMPDIR", &ctx.tmp)
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUSTUP_TOOLCHAIN")
        .args([
            "test",
            "--locked",
            "--offline",
            "-p",
            "litze",
            "--test",
            "agent_cli",
        ])
        .args([TEST, "--", "--exact", "--color", "never"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let outcome = classify(out.status.code(), &text)
        .map_err(|e| format!("{selection:?}: {e}\n{}", tail(&text)))?;
    verify_binary(&ctx.target.join("debug/litze"), &selection)?;
    lock(&ctx.log).push((selection, outcome));
    Ok(outcome)
}

/// Check the binary Cargo actually built, even when two source versions
/// have the same size and the filesystem has coarse modification times.
fn verify_binary(binary: &Path, selection: &[String]) -> Result<(), String> {
    let output = |arg: &str| {
        let out = Command::new(binary)
            .arg(arg)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("litze {arg} failed: {}", out.status));
        }
        String::from_utf8(out.stdout).map_err(|e| e.to_string())
    };
    let example: Value = serde_json::from_str(&output("example")?).map_err(|e| e.to_string())?;
    let help = output("help")?;
    verify_selection(&example, &help, selection)
}

fn verify_selection(example: &Value, help: &str, selection: &[String]) -> Result<(), String> {
    let has = |name| selection.iter().any(|entry| entry == name);
    let deadline = if has(A) { 8 } else { 6 };
    let (base, attempts, timeout) = if has(B) { (1, 4, 2) } else { (2, 3, 3) };
    let wording = if has(C) {
        "Show this help text"
    } else {
        "Show this help"
    };
    let expected = [
        ("/checks/0/limit_secs", json!(deadline)),
        (
            "/base/config~1retry.toml",
            json!(format!("attempts = {base}\n")),
        ),
        (
            "/base/config~1http.toml",
            json!(format!("timeout_secs = {base}\n")),
        ),
        (
            "/changes/0/edits/0/content",
            json!(format!("attempts = {attempts}\n")),
        ),
        (
            "/changes/1/edits/0/content",
            json!(format!("timeout_secs = {timeout}\n")),
        ),
    ];
    if !help.lines().any(|line| line.ends_with(wording))
        || expected
            .iter()
            .any(|(path, value)| example.pointer(path) != Some(value))
    {
        return Err(format!(
            "compiled CLI differs from staged selection {selection:?}"
        ));
    }
    Ok(())
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .get(lines.len().saturating_sub(30)..)
        .unwrap_or_default()
        .join("\n")
}

/// Accepts exactly one passing test, or exactly the expected assertion.
fn classify(code: Option<i32>, text: &str) -> Result<Outcome, String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let count = |pred: &dyn Fn(&str) -> bool| lines.iter().filter(|l| pred(l)).count();
    if count(&|l| l.starts_with("running ")) != 1 || count(&|l| l == "running 1 test") != 1 {
        return Err("expected exactly one test binary running one test".into());
    }
    let results: Vec<&&str> = lines
        .iter()
        .filter(|l| l.starts_with("test result: "))
        .collect();
    let [result] = results.as_slice() else {
        return Err(format!(
            "expected one test result line, found {}",
            results.len()
        ));
    };
    let ok_line = format!("test {TEST} ... ok");
    let failed_line = format!("test {TEST} ... FAILED");
    if code == Some(0)
        && result.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;")
        && count(&|l| l == ok_line) == 1
        && count(&|l| l.starts_with("test ") && l.contains(" ... ")) == 1
    {
        return Ok(Outcome::Pass);
    }
    let panic_at = format!("thread '{TEST}' ");
    let panic_line =
        |l: &str| l.starts_with(&panic_at) && l.ends_with("panicked at tests/agent_cli.rs:386:5:");
    if code == Some(101)
        && result.starts_with("test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured;")
        && count(&|l| l == failed_line) == 1
        && count(&|l| l.starts_with("test ") && l.contains(" ... ")) == 1
        && count(&panic_line) == 1
        && count(&|l| l.contains("panicked at")) == 1
        && text.matches(EXPECTED_PANIC).count() == 1
    {
        return Ok(Outcome::ExpectedFail);
    }
    Err(format!("unexpected test outcome (exit {code:?}): {result}"))
}

fn validate(
    report: &Diagnosis,
    calls: usize,
    log: &[(Vec<String>, Outcome)],
    invalid: &[String],
) -> Result<(), String> {
    if let Some(err) = invalid.first() {
        return Err(err.clone());
    }
    let fails = |sel: &[String]| sel.iter().any(|n| n == A) && sel.iter().any(|n| n == B);
    let pairs = |v: &[&[&str]]| -> Vec<Vec<String>> {
        v.iter()
            .map(|s| s.iter().map(|n| (*n).to_owned()).collect())
            .collect()
    };
    let mut seen = BTreeSet::new();
    for record in &report.records {
        let want = if fails(&record.changes) {
            Status::Fail
        } else {
            Status::Pass
        };
        let reason_ok = match want {
            Status::Fail => record.reason.as_deref() == Some(FAIL_REASON),
            _ => record.reason.is_none(),
        };
        if record.status != want || !reason_ok || !seen.insert(record.changes.clone()) {
            return Err(format!("unexpected record {record:?}"));
        }
    }
    let mut logged = BTreeSet::new();
    for (sel, outcome) in log {
        let want = if fails(sel) {
            Outcome::ExpectedFail
        } else {
            Outcome::Pass
        };
        if *outcome != want || !logged.insert(sel.clone()) {
            return Err(format!("unexpected test outcome {sel:?}: {outcome:?}"));
        }
    }
    let checks = [
        (report.complete, "diagnosis incomplete"),
        (report.records.len() == BUDGET, "records != 8"),
        (report.evaluated == BUDGET, "evaluated != 8"),
        (report.checks_run == BUDGET, "checks_run != 8"),
        (calls == BUDGET, "cargo test calls != 8"),
        (logged == seen, "tested selections differ from records"),
        (
            report.minimal_failing == pairs(&[&[A, B]]),
            "minimal_failing != [A+B]",
        ),
        (
            report.largest_passing == pairs(&[&[A, C], &[B, C]]),
            "largest_passing != [A+C, B+C]",
        ),
    ];
    match checks.iter().find(|(ok, _)| !ok) {
        Some((_, what)) => Err(format!(
            "{what}: minimal {:?}, largest {:?}",
            report.minimal_failing, report.largest_passing
        )),
        None => Ok(()),
    }
}

fn clock_ticks() -> Result<u64, String> {
    let out = Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .map_err(|e| format!("getconf: {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|t| out.status.success() && *t > 0)
        .ok_or_else(|| "getconf CLK_TCK failed".to_owned())
}

/// utime + stime + cutime + cstime of this process, in clock ticks.
fn cpu_ticks() -> Result<u64, String> {
    let stat =
        fs::read_to_string("/proc/self/stat").map_err(|e| format!("/proc/self/stat: {e}"))?;
    parse_stat(&stat).ok_or_else(|| "unparsable /proc/self/stat".to_owned())
}

fn parse_stat(stat: &str) -> Option<u64> {
    // Fields 14..=17 (1-based); field 3 is the first after the command name.
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields
        .get(11..15)?
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.parse().ok()?))
}

/// Nearest-rank percentile of sorted values.
fn nearest_rank(sorted: &[u128], percent: usize) -> Option<u128> {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

fn summary(sorted: &[u128]) -> Value {
    json!({
        "p50": nearest_rank(sorted, 50),
        "p95": nearest_rank(sorted, 95),
        "max": sorted.last(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passing() -> String {
        format!(
            "running 1 test\ntest {TEST} ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 30 filtered out; finished in 0.1s\n"
        )
    }

    fn failing(panic: &str) -> String {
        format!(
            "running 1 test\ntest {TEST} ... FAILED\n\nfailures:\n\n---- {TEST} stdout ----\n\nthread '{TEST}' (42) panicked at tests/agent_cli.rs:386:5:\n{panic}note: run with `RUST_BACKTRACE=1`\n\nfailures:\n    {TEST}\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 30 filtered out; finished in 0.1s\n"
        )
    }

    #[test]
    fn classifies_only_the_two_expected_outcomes() {
        assert_eq!(classify(Some(0), &passing()), Ok(Outcome::Pass));
        assert_eq!(
            classify(Some(101), &failing(EXPECTED_PANIC)),
            Ok(Outcome::ExpectedFail)
        );
        let other = "assertion `left == right` failed\n  left: 1\n right: 0\n";
        assert!(classify(Some(101), &failing(other)).is_err());
        assert!(classify(Some(101), &passing()).is_err());
        assert!(classify(Some(0), &failing(EXPECTED_PANIC)).is_err());
        assert!(
            classify(
                Some(101),
                "error[E0308]: mismatched types\nerror: could not compile"
            )
            .is_err()
        );
        let none = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 31 filtered out\n";
        assert!(classify(Some(0), none).is_err());
        assert!(classify(None, &passing()).is_err());
    }

    #[test]
    fn detects_a_stale_binary_even_when_the_selected_test_would_pass() {
        let example = json!({
            "checks": [{"limit_secs": 6}],
            "base": {"config/retry.toml": "attempts = 2\n", "config/http.toml": "timeout_secs = 2\n"},
            "changes": [{"edits": [{"content": "attempts = 3\n"}]}, {"edits": [{"content": "timeout_secs = 3\n"}]}]
        });
        let help = "  help   Show this help";
        assert!(verify_selection(&example, help, &[]).is_ok());
        for name in [A, B, C] {
            assert!(verify_selection(&example, help, &[name.to_owned()]).is_err());
        }
    }

    #[test]
    fn substitution_requires_exactly_one_match() {
        let sub = Sub {
            path: "p",
            from: "x = 6;",
            to: "x = 8;",
        };
        assert_eq!(substitute("a x = 6; b", &sub), Ok("a x = 8; b".to_owned()));
        assert!(substitute("none", &sub).is_err());
        assert!(substitute("x = 6; x = 6;", &sub).is_err());
    }

    #[test]
    fn parses_cpu_ticks_and_percentiles() {
        let stat = "123 (a) b) S 1 2 3 4 5 6 7 8 9 10 100 20 3 4 20 0 1 0";
        assert_eq!(parse_stat(stat), Some(127));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(nearest_rank(&[1, 2, 3, 4, 5], 50), Some(3));
        assert_eq!(nearest_rank(&[1, 2, 3, 4, 5], 95), Some(5));
        assert_eq!(nearest_rank(&[], 95), None);
    }
}
