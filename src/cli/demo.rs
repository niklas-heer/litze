//! The retry-deadline demonstration, as text and as JSON, and the example
//! request printed by `litze example`.

use std::collections::BTreeMap;

use litze::{ComposeError, Snapshot, Verdict, View, compose, verify};
use serde_json::{Value, json};

use super::checks::{self, CheckSpec, DEADLINE_SECS, HTTP, RETRY};
use super::request::{ChangeSpec, EditSpec, Request};
use super::{FORMAT_VERSION, Failure};

fn report(out: &mut Vec<String>, view: &dyn View, verdict: &Verdict) {
    let detail = CheckSpec::deadline().evaluate(view).detail;
    let status = if verdict.passed() { "pass" } else { "FAIL" };
    out.push(format!("  check deadline: {detail}  {status}\n"));
}

/// The human-readable demo.
pub fn text() -> String {
    let mut out = Vec::new();
    let base = Snapshot::new([(RETRY, "attempts = 2\n"), (HTTP, "timeout_secs = 2\n")]);
    let check = CheckSpec::deadline().to_check();

    out.push("Two agents, one six-second deadline\n\n".into());
    out.push(format!("base {} ({} files)\n", base.id(), base.len()));
    report(&mut out, &base, &verify(&base, &[&check]));

    let mut agent_a = base.fork("agent-a");
    agent_a.write(RETRY, "attempts = 3\n");
    out.push(format!("\n{}: {RETRY} attempts 2 -> 3\n", agent_a.name()));
    report(&mut out, &agent_a, &verify(&agent_a, &[&check]));

    let mut agent_b = base.fork("agent-b");
    agent_b.write(HTTP, "timeout_secs = 3\n");
    out.push(format!(
        "\n{}: {HTTP} timeout_secs 2 -> 3\n",
        agent_b.name()
    ));
    report(&mut out, &agent_b, &verify(&agent_b, &[&check]));

    out.push("\ncompose agent-a + agent-b\n".into());
    match compose(&base, &[agent_a.change(), agent_b.change()]) {
        Ok(candidate) => {
            let paths: Vec<&str> = candidate.edits().map(|(path, _)| path).collect();
            out.push(format!(
                "  no conflicts; candidate changes {}\n",
                paths.join(", ")
            ));
            let checked = candidate.check(&[&check]);
            report(&mut out, &candidate, checked.verdict());
            if checked.accept().is_some() {
                out.push("  candidate accepted\n".into());
            } else {
                out.push("  candidate rejected: each change passes alone, together they miss the deadline\n".into());
            }
        }
        Err(err) => out.push(format!("  {err}\n")),
    }

    let mut agent_c = base.fork("agent-c");
    if let Err(err) = agent_c.delete(HTTP) {
        out.push(format!("  {err}\n"));
    }
    out.push(format!(
        "\n{}: deletes {HTTP}\ncompose agent-b + agent-c\n",
        agent_c.name()
    ));
    match compose(&base, &[agent_b.change(), agent_c.change()]) {
        Ok(_) => out.push("  unexpectedly composed\n".into()),
        Err(ComposeError::Conflicts(conflicts)) => {
            for conflict in conflicts {
                out.push(format!("  {conflict}\n"));
            }
            out.push("  candidate not built: no change wins by default\n".into());
        }
        Err(err) => out.push(format!("  {err}\n")),
    }

    out.push(format!(
        "\nbase unchanged: {} ({RETRY}: attempts = 2)\n",
        base.id()
    ));
    out.concat()
}

fn write(path: &str, content: &str) -> EditSpec {
    EditSpec::Write {
        path: path.to_string(),
        content: content.to_string(),
    }
}

fn base_files() -> BTreeMap<String, String> {
    BTreeMap::from([
        (RETRY.to_string(), "attempts = 2\n".to_string()),
        (HTTP.to_string(), "timeout_secs = 2\n".to_string()),
    ])
}

fn agent_a() -> ChangeSpec {
    ChangeSpec {
        name: "agent-a".into(),
        edits: vec![write(RETRY, "attempts = 3\n")],
    }
}

fn agent_b() -> ChangeSpec {
    ChangeSpec {
        name: "agent-b".into(),
        edits: vec![write(HTTP, "timeout_secs = 3\n")],
    }
}

/// The request `litze example` prints: two interacting changes and an
/// unrelated documentation change, checked against the deadline.
pub fn example() -> Request {
    let mut base = base_files();
    base.insert("docs/retries.md".into(), "# Retries\n".into());
    Request {
        version: FORMAT_VERSION,
        base,
        changes: vec![
            agent_a(),
            agent_b(),
            ChangeSpec {
                name: "agent-docs".into(),
                edits: vec![write(
                    "docs/retries.md",
                    "# Retries\n\nRequests retry within a six-second deadline.\n",
                )],
            },
        ],
        select: None,
        checks: vec![CheckSpec::deadline()],
        resolutions: Vec::new(),
        expect_candidate: None,
    }
}

/// [`example`] as JSON.
pub fn example_value() -> Value {
    serde_json::to_value(example()).unwrap_or(Value::Null)
}

/// The demo as one JSON document: the request, the base's check results and
/// the outcome of each selection the text demo shows.
pub fn json() -> Result<Value, Failure> {
    let request = Request {
        version: FORMAT_VERSION,
        base: base_files(),
        changes: vec![
            agent_a(),
            agent_b(),
            ChangeSpec {
                name: "agent-c".into(),
                edits: vec![EditSpec::Delete { path: HTTP.into() }],
            },
        ],
        select: None,
        checks: vec![CheckSpec::deadline()],
        resolutions: Vec::new(),
        expect_candidate: None,
    };
    let base = Snapshot::new(request.base.iter());
    let (base_passed, base_checks) = checks::outcomes(&base, &request.checks);

    let mut runs = Vec::new();
    for select in [
        vec!["agent-a"],
        vec!["agent-b"],
        vec!["agent-a", "agent-b"],
        vec!["agent-b", "agent-c"],
    ] {
        let mut run = request.clone();
        run.select = Some(select.iter().map(ToString::to_string).collect());
        let outcome = super::verify_command(&run)?;
        runs.push(json!({ "select": select, "exit": outcome.exit, "result": outcome.value }));
    }

    Ok(json!({
        "version": FORMAT_VERSION,
        "command": "demo",
        "status": "shown",
        "request": request,
        "base": {
            "id": base.tree_id().to_string(),
            "status": if base_passed { "pass" } else { "fail" },
            "checks": base_checks,
        },
        "runs": runs,
        "deadline_secs": DEADLINE_SECS,
    }))
}
