//! Review two agents' changes to a build status client by compiling and running its
//! real Rust tests against each combination. The sources stay in memory; each
//! test run gets its own throwaway directory.
use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use litze::{Change, Check, Snapshot, View, compose};

const RETRY: &str = "builds/src/retry.rs";
const TIMEOUT: &str = "builds/src/timeout.rs";

/// Trusted fixture sources, compiled only inside the scratch directory.
const BASE: [(&str, &str); 4] = [
    ("builds/src/lib.rs", include_str!("review/lib.rs")),
    (RETRY, include_str!("review/retry.rs")),
    (TIMEOUT, include_str!("review/timeout.rs")),
    ("builds/src/deadline.rs", include_str!("review/deadline.rs")),
];
const CAPPED_TIMEOUT: &str = include_str!("review/timeout_capped.rs");

/// The outcome of one `rustc --test` run.
enum Outcome {
    Pass(String),
    Fail(String),
}

/// Compiles and runs the build status client's tests. Removes its files on drop.
struct Tester {
    root: PathBuf,
    runs: AtomicUsize,
    last: Mutex<Option<Result<Outcome, String>>>,
}

impl Tester {
    fn new() -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!("litze-review-{}-{nanos}", std::process::id());
        let root = std::env::temp_dir().join(name);
        // `create_dir` fails if the directory exists, so no run reuses old files.
        fs::create_dir(&root).map_err(|error| format!("{}: {error}", root.display()))?;
        Ok(Self {
            root,
            runs: AtomicUsize::new(0),
            last: Mutex::new(None),
        })
    }

    /// Writes every file of `view` to a fresh directory, then builds and runs
    /// the tests. `Err` means the review itself broke, not the code under test.
    fn run(&self, view: &dyn View) -> Result<Outcome, String> {
        let run = self
            .root
            .join(format!("run-{}", self.runs.fetch_add(1, Ordering::Relaxed)));
        for path in view.paths() {
            let relative = Path::new(path);
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err(format!("refusing to write {path}"));
            }
            let target = run.join(relative);
            let content = view.read(path).ok_or_else(|| format!("{path} vanished"))?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::write(&target, content).map_err(|error| error.to_string())?;
        }

        let binary = run.join("builds-tests");
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let build = Command::new(rustc)
            .args(["--test", "--edition", "2024", "--crate-name", "builds"])
            .args(["-D", "warnings", "-C", "debuginfo=0", "--color", "never"])
            .arg(run.join("builds/src/lib.rs"))
            .arg("-o")
            .arg(&binary)
            .output()
            .map_err(|error| format!("could not start rustc: {error}"))?;
        if !build.status.success() {
            return Err(format!(
                "rustc rejected the candidate:\n{}",
                String::from_utf8_lossy(&build.stderr)
            ));
        }

        let test = Command::new(&binary)
            .args(["--nocapture", "--test-threads", "1", "--color", "never"])
            .env_remove("RUST_BACKTRACE")
            .output()
            .map_err(|error| format!("could not start the tests: {error}"))?;
        let stdout = String::from_utf8_lossy(&test.stdout);
        let stderr = String::from_utf8_lossy(&test.stderr);
        let report = stdout
            .lines()
            .find_map(|line| line.find("gives up after").map(|at| line[at..].to_owned()));
        let summary = stdout.lines().find(|line| line.starts_with("test result:"));
        match (test.status.code(), summary, report) {
            (Some(0), Some(line), Some(report)) if line.contains("2 passed; 0 failed") => {
                Ok(Outcome::Pass(report))
            }
            (Some(101), Some(line), Some(_)) if line.contains("1 passed; 1 failed") => {
                // The test's own panic message follows the "panicked at" line.
                let message = stderr
                    .lines()
                    .skip_while(|line| !line.contains("panicked at"))
                    .nth(1)
                    .filter(|message| message.starts_with("gives up after"));
                message
                    .map(|message| Outcome::Fail(message.to_owned()))
                    .ok_or_else(|| format!("unexpected test failure:\n{stdout}{stderr}"))
            }
            _ => Err(format!("unexpected test result:\n{stdout}{stderr}")),
        }
    }

    /// The outcome the check recorded most recently.
    fn take_last(&self) -> Result<Outcome, String> {
        self.last
            .lock()
            .map_err(|_| "test state poisoned".to_owned())?
            .take()
            .ok_or_else(|| "the tests did not run".to_owned())?
    }
}

impl Drop for Tester {
    fn drop(&mut self) {
        // Best effort: nothing outside this directory was written.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The shared base, the required check and where it runs.
struct Review<'a> {
    base: &'a Snapshot,
    check: &'a Check,
    tester: &'a Tester,
}

impl Review<'_> {
    /// Composes `changes`, runs the tests and prints one line. Returns the
    /// accepted snapshot when the tests passed.
    fn run(
        &self,
        label: &str,
        changes: &[Change],
        expect_pass: bool,
    ) -> Result<Option<Snapshot>, Box<dyn Error>> {
        let candidate = compose(self.base, changes)?;
        let checked = candidate.check(&[self.check]);
        let outcome = self.tester.take_last()?;
        let passed = match &outcome {
            Outcome::Pass(report) => {
                println!("{label:<22} PASS  {report}");
                true
            }
            Outcome::Fail(reason) => {
                println!("{label:<22} FAIL  {reason}");
                false
            }
        };
        let accepted = checked.accept();
        if passed != expect_pass || accepted.is_some() != expect_pass {
            return Err(format!("unexpected verdict for {label}").into());
        }
        Ok(accepted)
    }
}

fn replace_once(text: &str, from: &str, to: &str) -> Result<String, String> {
    if text.matches(from).count() == 1 {
        Ok(text.replacen(from, to, 1))
    } else {
        Err(format!("expected exactly one {from:?}"))
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let tester = Arc::new(Tester::new()?);
    let runner = Arc::clone(&tester);
    let tests = Check::new("builds tests", move |view| {
        let outcome = runner.run(view);
        let verdict = match &outcome {
            Ok(Outcome::Pass(_)) => Ok(()),
            Ok(Outcome::Fail(reason)) | Err(reason) => Err(reason.clone()),
        };
        if let Ok(mut last) = runner.last.lock() {
            *last = Some(outcome);
        }
        verdict
    });

    let base = Snapshot::new(BASE);
    let old_retry = base.read_str(RETRY).ok_or("missing retry.rs")?;
    let old_timeout = base.read_str(TIMEOUT).ok_or("missing timeout.rs")?;

    // Two agents work in parallel, each in its own file.
    let mut retry_agent = base.fork("retry");
    retry_agent.write(RETRY, replace_once(old_retry, "= 2;", "= 3;")?);
    let retry = retry_agent.change();

    let mut timeout_agent = base.fork("timeout");
    let longer = replace_once(old_timeout, "from_secs(2)", "from_secs(3)")?;
    timeout_agent.write(TIMEOUT, longer);
    let timeout = timeout_agent.change();

    let review = Review {
        base: &base,
        check: &tests,
        tester: &tester,
    };
    review.run("Allow 3 attempts", std::slice::from_ref(&retry), true)?;
    review.run("Wait 3 s per attempt", std::slice::from_ref(&timeout), true)?;
    review.run("Both changes", &[retry.clone(), timeout], false)?;

    // The timeout agent revises its change. The retry agent keeps drafting.
    timeout_agent.write(TIMEOUT, CAPPED_TIMEOUT);
    let capped = timeout_agent.change();
    let draft = replace_once(old_retry, "= 2;", "= 5;")?;
    retry_agent.write(RETRY, &draft);

    let accepted = review
        .run("Retry + capped wait", &[retry, capped], true)?
        .ok_or("the capped wait was not accepted")?;

    let kept = accepted.read_str(RETRY) == Some(old_retry.replacen("= 2;", "= 3;", 1).as_str())
        && accepted.read_str(TIMEOUT) == Some(CAPPED_TIMEOUT)
        && base.read_str(RETRY) == Some(old_retry)
        && retry_agent.read_str(RETRY) == Some(draft.as_str());
    if !kept {
        return Err("the accepted snapshot differs from the tested candidate".into());
    }
    println!();
    println!("Accepted snapshot {}, exactly as tested", accepted.id());
    println!("Still private: the retry agent's next draft (5 attempts)");
    Ok(())
}
