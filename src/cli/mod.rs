//! Local agent workspaces, the text demo and versioned JSON commands.

mod checks;
mod demo;
mod report;
mod request;
mod team;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::process::ExitCode;

use litze::{Candidate, Check, ComposeError, Conflict, View, compose, compose_with};
use serde_json::{Value, json};

use checks::CheckSpec;
use request::{Request, ResolutionSpec, Scenario};

/// Version of the JSON request and response formats.
pub const FORMAT_VERSION: u64 = 1;

/// The result is negative: unresolved conflicts or a failing check.
const EXIT_NEGATIVE: u8 = 1;
/// The command line is wrong.
const EXIT_USAGE: u8 = 2;
/// The request cannot be read or is invalid.
const EXIT_INPUT: u8 = 3;
/// The request refers to revisions or a candidate that no longer match.
const EXIT_STALE: u8 = 4;

const USAGE: &str = "\
Usage: litze <command>

Agent workspaces (run start, apply, recover and advance at the Git root):
  start SESSION AGENT...           Give each agent a directory based on HEAD
  status [--json] SESSION          See each agent's edits and saved reviews
  try SESSION REVIEW AGENT...      Freeze selected edits in SESSION/reviews/REVIEW
      [--from REPO SOURCE DEST]    Include a file from another local Git commit
  advance SESSION NEXT             Carry live drafts to HEAD in a new session
      [--after REVIEW]...          Account for committed review paths
  diff SESSION REVIEW              Print the frozen changes as a patch
  diff SESSION --agent NAME        Compare one live draft with the session base
      [--edits | --json]           Show the exact text changes within lines
  apply SESSION REVIEW             Bring reviewed changes back without staging
  recover SESSION REVIEW           Finish an interrupted apply
      [--identity ID]              Guard diff, apply or recover by review ID

Examples and JSON commands:
  demo [--json]                    Show two agents whose changes pass alone and fail together
  example                          Print an example JSON request
  compose --json                   Combine the request's changes (request on stdin)
  verify --json                    Combine them and run the request's checks
  diagnose --budget N --json       Test up to N selections to find interacting changes
  explain conflict --json          Describe each conflict and the resolutions it accepts
  help                             Show this help
  version                          Show the version

Compose, verify, diagnose and explain read JSON from standard input. See docs/cli.md.
";

/// A versioned error with a stable code and exit status.
#[derive(Debug)]
pub struct Failure {
    code: &'static str,
    message: String,
    exit: u8,
    details: Option<Value>,
}

impl Failure {
    /// The request cannot be used.
    pub const fn input(code: &'static str, message: String) -> Self {
        Self {
            code,
            message,
            exit: EXIT_INPUT,
            details: None,
        }
    }

    /// The request refers to inputs that have changed since.
    const fn stale(code: &'static str, message: String) -> Self {
        Self {
            code,
            message,
            exit: EXIT_STALE,
            details: None,
        }
    }

    const fn usage(message: String) -> Self {
        Self {
            code: "usage",
            message,
            exit: EXIT_USAGE,
            details: None,
        }
    }

    /// Adds structured context.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    fn to_json(&self, command: &str) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let (Some(details), Value::Object(map)) = (&self.details, &mut error) {
            map.insert("details".into(), details.clone());
        }
        json!({
            "version": FORMAT_VERSION,
            "command": command,
            "status": "error",
            "error": error,
        })
    }
}

/// A command's JSON document and exit status.
struct Outcome {
    value: Value,
    exit: u8,
}

/// Runs the command line and returns the process exit status.
pub fn run(args: &[String]) -> ExitCode {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [
            "start" | "status" | "advance" | "recover" | "try" | "diff" | "apply",
            ..,
        ] => {
            return match team::run(args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("litze: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        [] | ["help" | "-h" | "--help"] => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["version" | "-V" | "--version"] => {
            println!("litze {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["demo"] => {
            print!("{}", demo::text());
            return ExitCode::SUCCESS;
        }
        ["example"] => {
            return emit_pretty(&demo::example_value());
        }
        _ => {}
    }

    let json = words.contains(&"--json");
    let mut budget: Option<&str> = None;
    let mut positional = Vec::new();
    let mut iter = words.iter();
    let mut bad_flag = None;
    while let Some(&word) = iter.next() {
        match word {
            "--json" => {}
            "--budget" if budget.is_some() => bad_flag = Some("duplicate --budget"),
            _ if word.starts_with("--budget=") && budget.is_some() => {
                bad_flag = Some("duplicate --budget");
            }
            "--budget" => budget = Some(iter.next().copied().unwrap_or("")),
            _ if word.starts_with("--budget=") => budget = word.get("--budget=".len()..),
            _ if word.starts_with('-') => bad_flag = Some(word),
            _ => positional.push(word),
        }
    }

    let command = match positional.as_slice() {
        ["demo"] => "demo",
        ["compose"] => "compose",
        ["verify"] => "verify",
        ["diagnose"] => "diagnose",
        ["explain", "conflict"] => "explain-conflict",
        _ => {
            if json {
                return emit(
                    &Failure::usage("unknown command".to_string()).to_json("unknown"),
                    EXIT_USAGE,
                );
            }
            eprintln!("litze: unknown arguments: {}\n\n{USAGE}", words.join(" "));
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if !json {
        eprintln!(
            "litze: {} needs --json; it has no text output yet\n\n{USAGE}",
            positional.join(" ")
        );
        return ExitCode::from(EXIT_USAGE);
    }

    let result = if let Some(flag) = bad_flag {
        Err(Failure::usage(format!("invalid option {flag}")))
    } else {
        dispatch(command, budget)
    };
    match result {
        Ok(outcome) => emit(&outcome.value, outcome.exit),
        Err(failure) => emit(&failure.to_json(command), failure.exit),
    }
}

fn dispatch(command: &str, budget: Option<&str>) -> Result<Outcome, Failure> {
    let budget =
        match (command, budget) {
            ("diagnose", Some(text)) => Some(text.parse::<usize>().map_err(|_| {
                Failure::usage(format!("--budget needs a whole number, not {text:?}"))
            })?),
            ("diagnose", None) => {
                return Err(Failure::usage("diagnose needs --budget N".to_string()));
            }
            (_, Some(_)) => {
                return Err(Failure::usage(format!("{command} does not take --budget")));
            }
            (_, None) => None,
        };
    if command == "demo" {
        return Ok(Outcome {
            value: demo::json()?,
            exit: 0,
        });
    }

    let request = request::parse(&read_stdin()?)?;
    match (command, budget) {
        ("compose", _) => compose_command(&request),
        ("verify", _) => verify_command(&request),
        ("diagnose", Some(budget)) => diagnose_command(&request, budget),
        _ => explain_command(&request),
    }
}

fn read_stdin() -> Result<String, Failure> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| Failure::input("invalid-input", format!("cannot read stdin: {err}")))?;
    Ok(text)
}

fn emit(value: &Value, exit: u8) -> ExitCode {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::from(exit)
        }
        Err(err) => {
            eprintln!("litze: cannot encode output: {err}");
            ExitCode::FAILURE
        }
    }
}

fn emit_pretty(value: &Value) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("litze: cannot encode output: {err}");
            ExitCode::FAILURE
        }
    }
}

/// A composition outcome after applying the request's resolutions.
enum Combined {
    Built {
        candidate: Candidate,
        applied: Vec<ResolutionSpec>,
    },
    Conflicts(Vec<Conflict>),
}

/// Composes the selection, applying resolutions only while every
/// participant's revision still matches the one the decision names.
fn combine(scenario: &Scenario, request: &Request) -> Result<Combined, Failure> {
    let mut pending = BTreeMap::new();
    for spec in &request.resolutions {
        if pending.insert(spec.conflict, spec).is_some() {
            return Err(Failure::input(
                "invalid-request",
                format!("conflict {} has more than one resolution", spec.conflict),
            ));
        }
    }
    let revisions = scenario.revisions();
    let mut chosen = Vec::new();
    let mut applied = Vec::new();
    // A rename decision may reveal a second conflict at the destination.
    // Retry only when at least one pending decision has just been consumed.
    let combined = loop {
        match compose_with(&scenario.base, &scenario.changes, &chosen) {
            Ok(candidate) => break Combined::Built { candidate, applied },
            Err(ComposeError::Conflicts(conflicts)) => {
                let previous = pending.len();
                for conflict in &conflicts {
                    let Some(spec) = pending.remove(&conflict.id()) else {
                        continue;
                    };
                    let current = report::participants(conflict, &revisions);
                    if spec.path != conflict.path || spec.revisions != current {
                        return Err(Failure::stale(
                            "stale-resolution",
                            format!("the participants or revisions changed for {}", spec.path),
                        )
                        .with_details(json!({
                            "path": spec.path,
                            "submitted": spec.revisions,
                            "current": current,
                        })));
                    }
                    let resolution = spec.resolve(conflict).map_err(|err| {
                        Failure::input(
                            "invalid-request",
                            format!("cannot choose {} for {}: {err}", spec.choose, spec.path),
                        )
                    })?;
                    chosen.push(resolution);
                    applied.push(spec.clone());
                }
                if previous == pending.len() {
                    break Combined::Conflicts(conflicts);
                }
            }
            Err(ComposeError::StaleResolutions(_)) => {
                return Err(Failure::stale(
                    "stale-resolution",
                    "a choice no longer applies after another decision".into(),
                ));
            }
            Err(err) => return Err(Failure::input("invalid-request", err.to_string())),
        }
    };
    if let Some(spec) = pending.values().next() {
        let current = match &combined {
            Combined::Built { .. } => None,
            Combined::Conflicts(rows) => rows
                .iter()
                .find(|c| c.path == spec.path)
                .map(|c| report::participants(c, &revisions)),
        };
        return Err(Failure::stale(
            "stale-resolution", format!("conflict {} no longer applies at {}", spec.conflict, spec.path),
        ).with_details(json!({"path":spec.path, "conflict":spec.conflict,"submitted":spec.revisions, "current":current})));
    }

    if let Some(expected) = &request.expect_candidate {
        let found = match &combined {
            Combined::Built { candidate, .. } => Some(candidate.id().to_string()),
            Combined::Conflicts(_) => None,
        };
        if found.as_deref() != Some(expected.as_str()) {
            return Err(Failure::stale(
                "candidate-mismatch",
                format!("expected candidate {expected}, the request produces another result"),
            )
            .with_details(json!({ "expected": expected, "found": found })));
        }
    }
    Ok(combined)
}

fn header(command: &str, scenario: &Scenario) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("version".into(), json!(FORMAT_VERSION));
    map.insert("command".into(), json!(command));
    map.insert("base".into(), json!(scenario.base.tree_id().to_string()));
    map.insert("changes".into(), report::changes(&scenario.changes));
    map
}

fn compose_command(request: &Request) -> Result<Outcome, Failure> {
    let scenario = request::build(request)?;
    let mut doc = header("compose", &scenario);
    let exit = match combine(&scenario, request)? {
        Combined::Built { candidate, applied } => {
            doc.insert("status".into(), json!("composed"));
            doc.insert("candidate".into(), report::candidate(&candidate));
            doc.insert("resolutions".into(), json!(applied));
            0
        }
        Combined::Conflicts(conflicts) => {
            doc.insert("status".into(), json!("conflicts"));
            doc.insert(
                "conflicts".into(),
                explanations(&conflicts, &scenario, request),
            );
            EXIT_NEGATIVE
        }
    };
    Ok(Outcome {
        value: Value::Object(doc),
        exit,
    })
}

fn validate_checks(specs: &[CheckSpec]) -> Result<(), Failure> {
    if specs.is_empty() {
        return Err(Failure::input(
            "invalid-request",
            "add at least one check; an empty check list never passes".to_string(),
        ));
    }
    let mut names = BTreeSet::new();
    for spec in specs {
        if !names.insert(spec.name()) {
            return Err(Failure::input(
                "invalid-request",
                format!("two checks are named {}", spec.name()),
            ));
        }
    }
    Ok(())
}

fn verify_command(request: &Request) -> Result<Outcome, Failure> {
    validate_checks(&request.checks)?;
    let scenario = request::build(request)?;
    let mut doc = header("verify", &scenario);
    let exit = match combine(&scenario, request)? {
        Combined::Built { candidate, applied } => {
            let checks: Vec<Check> = request.checks.iter().map(CheckSpec::to_check).collect();
            let refs: Vec<&Check> = checks.iter().collect();
            let checked = candidate.check(&refs);
            let passed = checked.verdict().passed();
            // Report the same verdict that controls acceptance. Never rerun checks
            // to reconstruct their results for an agent.
            let rows = checked
                .verdict()
                .outcomes
                .iter()
                .map(|outcome| {
                    json!({
                        "name": outcome.check,
                        "status": if outcome.result.is_ok() { "pass" } else { "fail" },
                        "detail": outcome.result.as_ref().err(),
                    })
                })
                .collect();
            doc.insert(
                "evidence_id".into(),
                json!(checked.evidence_id().to_string()),
            );
            let accepted = checked
                .accept()
                .map(|snapshot| snapshot.tree_id().to_string());
            doc.insert("status".into(), json!(if passed { "pass" } else { "fail" }));
            doc.insert("candidate".into(), report::candidate(&candidate));
            doc.insert("resolutions".into(), json!(applied));
            doc.insert("checks".into(), Value::Array(rows));
            doc.insert("accepted".into(), json!(accepted));
            if passed { 0 } else { EXIT_NEGATIVE }
        }
        Combined::Conflicts(conflicts) => {
            doc.insert("status".into(), json!("conflicts"));
            doc.insert(
                "conflicts".into(),
                explanations(&conflicts, &scenario, request),
            );
            doc.insert("accepted".into(), Value::Null);
            EXIT_NEGATIVE
        }
    };
    Ok(Outcome {
        value: Value::Object(doc),
        exit,
    })
}

fn diagnose_command(request: &Request, budget: usize) -> Result<Outcome, Failure> {
    validate_checks(&request.checks)?;
    if !request.resolutions.is_empty() || request.expect_candidate.is_some() {
        return Err(Failure::input(
            "invalid-request",
            "diagnose tries many selections; remove resolutions and expect_candidate".to_string(),
        ));
    }
    let scenario = request::build(request)?;
    let check = checks::combined(&request.checks);
    let diagnosis =
        litze::diagnosis::diagnose(&scenario.base, &scenario.changes, &check, budget)
            .map_err(|err| Failure::input("diagnose-failed", format!("diagnosis failed: {err}")))?;
    let diagnosis = serde_json::to_value(&diagnosis).map_err(|err| {
        Failure::input("diagnose-failed", format!("cannot encode diagnosis: {err}"))
    })?;
    let mut doc = header("diagnose", &scenario);
    doc.insert("status".into(), json!("diagnosed"));
    doc.insert("budget".into(), json!(budget));
    doc.insert("check".into(), json!(check.name()));
    doc.insert("diagnosis".into(), diagnosis);
    Ok(Outcome {
        value: Value::Object(doc),
        exit: 0,
    })
}

fn explanations(conflicts: &[Conflict], scenario: &Scenario, request: &Request) -> Value {
    let revisions = scenario.revisions();
    Value::Array(
        conflicts
            .iter()
            .map(|conflict| {
                let exact = request
                    .resolutions
                    .iter()
                    .find(|spec| spec.conflict == conflict.id());
                // Old IDs can be shown as stale for an unambiguous path.
                // Never use a path match to actually apply a decision.
                let submitted = exact.or_else(|| {
                    if conflicts.iter().filter(|c| c.path == conflict.path).count() != 1 {
                        return None;
                    }
                    let mut matching = request
                        .resolutions
                        .iter()
                        .filter(|spec| spec.path == conflict.path);
                    let only = matching.next()?;
                    (matching.next().is_none()).then_some(only)
                });
                explain(conflict, scenario, &revisions, submitted)
            })
            .collect(),
    )
}

fn explain_command(request: &Request) -> Result<Outcome, Failure> {
    if request.expect_candidate.is_some() {
        return Err(Failure::input(
            "invalid-request",
            "explain conflict does not produce a candidate".into(),
        ));
    }
    let scenario = request::build(request)?;
    let mut conflicts = match compose(&scenario.base, &scenario.changes) {
        Ok(_) => Vec::new(),
        Err(ComposeError::Conflicts(conflicts)) => conflicts,
        Err(err) => return Err(Failure::input("invalid-request", err.to_string())),
    };
    conflicts.sort_by(|a, b| a.path.cmp(&b.path));

    let unused: Vec<_> = request
        .resolutions
        .iter()
        .filter(|spec| !conflicts.iter().any(|c| c.id() == spec.conflict))
        .map(|spec| spec.conflict)
        .collect();

    let mut doc = header("explain-conflict", &scenario);
    doc.insert(
        "status".into(),
        json!(if conflicts.is_empty() {
            "clean"
        } else {
            "conflicts"
        }),
    );
    doc.insert(
        "conflicts".into(),
        explanations(&conflicts, &scenario, request),
    );
    doc.insert("unused_resolutions".into(), json!(unused));
    Ok(Outcome {
        value: Value::Object(doc),
        exit: 0,
    })
}

fn explain(
    conflict: &Conflict,
    scenario: &Scenario,
    revisions: &BTreeMap<String, String>,
    supplied: Option<&ResolutionSpec>,
) -> Value {
    let mut row = report::conflict(conflict, revisions, &scenario.base);
    let current = report::participants(conflict, revisions);
    let names: Vec<&str> = current.keys().map(String::as_str).collect();
    let choices: Vec<Value> = conflict
        .sides
        .iter()
        .zip(conflict.occupants())
        .map(|((name, _), file)| {
            json!(ResolutionSpec {
                conflict: conflict.id(),
                file_id: *file,
                path: conflict.path.clone(),
                choose: name.clone(),
                revisions: current.clone(),
            })
        })
        .collect();
    let submitted = supplied.map(|spec| {
        let status = if spec.conflict != conflict.id() || spec.path != conflict.path || spec.revisions != current {
            "stale"
        } else if spec.resolve(conflict).is_err() {
            "invalid-choice"
        } else {
            "current"
        };
        json!({ "choose": spec.choose, "status": status, "conflict":spec.conflict, "file_id":spec.file_id })
    });
    if let Value::Object(map) = &mut row {
        map.insert(
            "base".into(),
            json!({
                "exists": scenario.base.read(&conflict.path).is_some(),
                "content": scenario.base.read(&conflict.path).map(String::from_utf8_lossy),
                "file_id": scenario.base.file_id(&conflict.path).map(|id| id.to_string()),
            }),
        );
        map.insert(
            "summary".into(),
            json!(format!(
                "{} conflict on {} involving {}. Choose which version to keep.",
                conflict.kind,
                conflict.path,
                names.join(", ")
            )),
        );
        map.insert("choices".into(), Value::Array(choices));
        map.insert("submitted".into(), json!(submitted));
    }
    row
}
