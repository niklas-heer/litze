//! Cross-process tests of the versioned JSON interface for agents.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn litze(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_litze"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run litze");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// Runs a JSON command and returns its exit code, raw stdout and parsed document.
fn run(args: &[&str], request: &Value) -> (i32, String, Value) {
    let output = litze(args, &request.to_string());
    let text = String::from_utf8(output.stdout).unwrap();
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("stdout is not one JSON document ({err}):\n{text}"));
    (output.status.code().unwrap(), text, value)
}

fn example() -> Value {
    let output = litze(&["example"], "");
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn conflict_request() -> Value {
    json!({
        "version": 1,
        "base": {
            "config/http.toml": "timeout_secs = 2\n",
            "config/retry.toml": "attempts = 2\n",
        },
        "changes": [
            { "name": "agent-c", "edits": [{ "op": "delete", "path": "config/http.toml" }] },
            { "name": "agent-b", "edits": [
                { "op": "write", "path": "config/http.toml", "content": "timeout_secs = 3\n" }
            ] },
        ],
        "checks": [{ "kind": "deadline" }],
    })
}

fn names(list: &Value) -> Vec<Vec<String>> {
    serde_json::from_value(list.clone()).unwrap()
}

fn error_code(value: &Value) -> &str {
    assert_eq!(value["status"], "error", "{value}");
    assert_eq!(value["version"], 1);
    value["error"]["code"].as_str().unwrap()
}

#[test]
fn example_composes_with_the_same_ids_in_separate_processes() {
    let request = example();
    assert_eq!(request["version"], 1);
    let (code, first, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 0, "{first}");
    assert_eq!(doc["command"], "compose");
    assert_eq!(doc["status"], "composed");
    assert_eq!(
        doc["candidate"]["changes"],
        json!(["agent-a", "agent-b", "agent-docs"])
    );
    let id = doc["candidate"]["id"].as_str().unwrap();
    assert_ne!(id, "");
    for change in doc["changes"].as_array().unwrap() {
        assert_ne!(change["revision_id"].as_str().unwrap(), "");
        assert_ne!(change["change_id"].as_str().unwrap(), "");
    }

    let (_, second, _) = run(&["compose", "--json"], &request);
    assert_eq!(first, second, "output differs between processes");
    assert!(first.ends_with('\n') && first.lines().count() == 1);
}

#[test]
fn change_order_in_the_request_does_not_change_any_output() {
    let request = example();
    let mut reversed = request.clone();
    reversed["changes"].as_array_mut().unwrap().reverse();
    let mut rotated = request.clone();
    rotated["changes"].as_array_mut().unwrap().rotate_left(1);
    for args in [
        &["compose", "--json"][..],
        &["verify", "--json"],
        &["diagnose", "--budget", "8", "--json"],
        &["explain", "conflict", "--json"],
    ] {
        let (_, expected, _) = run(args, &request);
        assert_eq!(run(args, &reversed).1, expected, "{args:?}");
        assert_eq!(run(args, &rotated).1, expected, "{args:?}");
    }
}

#[test]
fn verify_rejects_the_interaction_and_accepts_a_passing_subset() {
    let mut request = example();
    let (code, _, doc) = run(&["verify", "--json"], &request);
    assert_eq!(code, 1);
    assert_eq!(doc["status"], "fail");
    assert_eq!(doc["accepted"], Value::Null);
    assert_eq!(
        doc["checks"],
        json!([{ "name": "deadline", "status": "fail", "detail": "3 attempts x 3s = 9s (limit 6s)" }])
    );

    request["select"] = json!(["agent-docs", "agent-a"]);
    let (code, _, doc) = run(&["verify", "--json"], &request);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["status"], "pass");
    assert!(doc["accepted"].is_string());
    assert_eq!(
        doc["candidate"]["changes"],
        json!(["agent-a", "agent-docs"])
    );
}

#[test]
fn conflicts_report_sorted_sides_bound_to_revisions() {
    let request = conflict_request();
    let (code, _, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 1);
    assert_eq!(doc["status"], "conflicts");
    let revisions: Vec<(String, String)> = doc["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_string(),
                c["revision_id"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let conflict = &doc["conflicts"][0];
    assert_eq!(conflict["path"], "config/http.toml");
    assert_eq!(conflict["kind"], "delete/edit");
    let sides = conflict["sides"].as_array().unwrap();
    assert_eq!(sides.len(), 2);
    assert_eq!(sides[0]["change"], "agent-b");
    assert_eq!(sides[0]["op"], "write");
    assert_eq!(sides[0]["content"], "timeout_secs = 3\n");
    assert_eq!(sides[1]["change"], "agent-c");
    assert_eq!(sides[1]["op"], "delete");
    for side in sides {
        let (_, revision) = revisions
            .iter()
            .find(|(name, _)| side["change"] == name.as_str())
            .unwrap();
        assert_eq!(side["revision"], revision.as_str());
    }
}

#[test]
fn an_explained_choice_resolves_the_conflict_until_a_participant_changes() {
    let mut request = conflict_request();
    let (code, _, explained) = run(&["explain", "conflict", "--json"], &request);
    assert_eq!(code, 0);
    assert_eq!(explained["status"], "conflicts");
    let conflict = &explained["conflicts"][0];
    assert_eq!(conflict["base"]["exists"], true);
    assert_eq!(conflict["base"]["content"], "timeout_secs = 2\n");
    assert!(
        conflict["summary"]
            .as_str()
            .unwrap()
            .contains("agent-b, agent-c")
    );
    let choice = conflict["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choose"] == "agent-b")
        .unwrap()
        .clone();

    request["resolutions"] = json!([choice]);
    let (code, _, doc) = run(&["verify", "--json"], &request);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["status"], "pass");
    assert_eq!(doc["resolutions"], json!([choice]));
    let edits = doc["candidate"]["edits"].as_array().unwrap();
    assert!(edits.iter().any(|e| e["path"] == "config/http.toml"
        && e["op"] == "write"
        && e["content"] == "timeout_secs = 3\n"));
    let id = doc["candidate"]["id"].as_str().unwrap().to_string();

    request["expect_candidate"] = json!(id);
    assert_eq!(run(&["compose", "--json"], &request).0, 0);

    // agent-b revises its edit; the old decision must not carry over.
    request["changes"][1]["edits"][0]["content"] = json!("timeout_secs = 1\n");
    let (code, _, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 4);
    assert_eq!(error_code(&doc), "stale-resolution");
    assert_eq!(doc["error"]["details"]["path"], "config/http.toml");
    assert_ne!(
        doc["error"]["details"]["submitted"],
        doc["error"]["details"]["current"]
    );

    assert_eq!(run(&["explain", "conflict", "--json"], &request).0, 3);
    request.as_object_mut().unwrap().remove("expect_candidate");
    let (code, _, explained) = run(&["explain", "conflict", "--json"], &request);
    assert_eq!(code, 0);
    assert_eq!(explained["conflicts"][0]["submitted"]["status"], "stale");
}

#[test]
fn an_unexpected_candidate_is_rejected() {
    let mut request = example();
    request["expect_candidate"] = json!("not-the-candidate");
    let (code, _, doc) = run(&["verify", "--json"], &request);
    assert_eq!(code, 4);
    assert_eq!(error_code(&doc), "candidate-mismatch");
    assert_eq!(doc["error"]["details"]["expected"], "not-the-candidate");

    // A candidate ID from one selection does not vouch for another.
    request["select"] = json!(["agent-a"]);
    request.as_object_mut().unwrap().remove("expect_candidate");
    let (_, _, solo) = run(&["compose", "--json"], &request);
    request["expect_candidate"] = solo["candidate"]["id"].clone();
    assert_eq!(run(&["compose", "--json"], &request).0, 0);
    request["select"] = json!(["agent-a", "agent-docs"]);
    assert_eq!(run(&["compose", "--json"], &request).0, 4);
}

#[test]
fn a_resolution_without_a_conflict_is_stale() {
    let mut request = example();
    request["resolutions"] = json!([{
        "path": "config/http.toml",
        "choose": "agent-b",
        "revisions": { "agent-b": "x" },
        "conflict": "0".repeat(64),
    }]);
    let (code, _, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 4);
    assert_eq!(error_code(&doc), "stale-resolution");
}

#[test]
fn renames_and_invalid_edits() {
    let mut request = example();
    request["changes"].as_array_mut().unwrap().push(json!({
        "name": "agent-move",
        "edits": [{ "op": "rename", "from": "docs/retries.md", "to": "docs/retry.md" }],
    }));
    request["select"] = json!(["agent-a", "agent-move"]);
    let (code, _, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 0, "{doc}");
    let edits = doc["candidate"]["edits"].as_array().unwrap();
    assert!(edits.iter().any(|e| e["path"] == "docs/retry.md"));

    request["changes"][3]["edits"][0]["from"] = json!("docs/missing.md");
    let (code, _, doc) = run(&["compose", "--json"], &request);
    assert_eq!(code, 3);
    assert_eq!(error_code(&doc), "invalid-request");
    assert_eq!(
        doc["error"]["details"],
        json!({ "change": "agent-move", "edit": 0 })
    );
}

#[test]
fn malformed_requests_fail_with_versioned_errors() {
    let cases: Vec<(String, &str)> = vec![
        ("{not json".into(), "invalid-json"),
        (json!({ "version": 2 }).to_string(), "unsupported-version"),
        (json!({ "base": {} }).to_string(), "invalid-request"),
        (
            {
                let mut r = example();
                r["surprise"] = json!(true);
                r.to_string()
            },
            "invalid-request",
        ),
        (
            {
                let mut r = example();
                r["changes"][0]["edits"][0]["op"] = json!("chmod");
                r.to_string()
            },
            "invalid-request",
        ),
        (
            {
                let mut r = example();
                r["select"] = json!(["agent-z"]);
                r.to_string()
            },
            "invalid-request",
        ),
        (
            {
                let mut r = example();
                r["changes"][1]["name"] = json!("agent-a");
                r.to_string()
            },
            "invalid-request",
        ),
        (
            {
                let mut r = example();
                r["checks"] = json!([]);
                r.to_string()
            },
            "invalid-request",
        ),
        (
            {
                let mut r = example();
                r["checks"] = json!([{ "kind": "shell", "command": "true" }]);
                r.to_string()
            },
            "invalid-request",
        ),
    ];
    for (stdin, code) in cases {
        let output = litze(&["verify", "--json"], &stdin);
        assert_eq!(output.status.code(), Some(3), "{stdin}");
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error_code(&doc), code, "{stdin}");
        assert_eq!(doc["command"], "verify");
    }
}

fn assert_json_usage(args: &[&str]) {
    // Invalid arguments can close stdin before the parent writes a request.
    let output = litze(args, "");
    assert_eq!(output.status.code(), Some(2), "{args:?}");
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error_code(&doc), "usage", "{args:?}");
}

#[test]
fn command_line_mistakes_exit_with_usage_status() {
    let output = litze(&["compose"], "");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("needs --json")
    );

    for args in [
        &["diagnose", "--json"][..],
        &["diagnose", "--budget", "many", "--json"],
        &["compose", "--budget", "3", "--json"],
        &["compose", "--json", "--fast"],
    ] {
        assert_json_usage(args);
    }
}

#[test]
fn full_diagnosis_isolates_the_interacting_pair() {
    let (code, first, doc) = run(&["diagnose", "--budget", "8", "--json"], &example());
    assert_eq!(code, 0, "{first}");
    assert_eq!(doc["status"], "diagnosed");
    assert_eq!(doc["budget"], 8);
    let diagnosis = &doc["diagnosis"];
    assert_eq!(diagnosis["complete"], true);
    assert_eq!(
        names(&diagnosis["minimal_failing"]),
        vec![vec!["agent-a".to_string(), "agent-b".to_string()]]
    );
    let passing = names(&diagnosis["largest_passing"]);
    assert!(passing.contains(&vec!["agent-a".to_string(), "agent-docs".to_string()]));
    assert!(passing.contains(&vec!["agent-b".to_string(), "agent-docs".to_string()]));
    assert_eq!(diagnosis["records"].as_array().unwrap().len(), 8);

    let (_, second, _) = run(&["diagnose", "--budget", "8", "--json"], &example());
    assert_eq!(first, second);
}

#[test]
fn a_small_budget_reports_an_incomplete_diagnosis() {
    let (code, _, doc) = run(&["diagnose", "--budget", "3", "--json"], &example());
    assert_eq!(code, 0);
    let diagnosis = &doc["diagnosis"];
    assert_eq!(diagnosis["complete"], false);
    let tested = diagnosis["records"].as_array().unwrap();
    assert_eq!(tested.len(), 3);
    for record in tested {
        assert!(["pass", "fail", "conflict"].contains(&record["status"].as_str().unwrap()));
    }
    let untested = &diagnosis["untested"];
    assert_eq!(untested, 5);
}

#[test]
fn diagnosis_does_not_take_conflict_decisions() {
    let mut request = conflict_request();
    request["resolutions"] = json!([]);
    request["expect_candidate"] = json!("x");
    let (code, _, doc) = run(&["diagnose", "--budget", "4", "--json"], &request);
    assert_eq!(code, 3);
    assert_eq!(error_code(&doc), "invalid-request");
}

#[test]
fn demo_json_is_deterministic_and_shows_each_outcome() {
    let first = litze(&["demo", "--json"], "");
    assert!(first.status.success());
    assert_eq!(first.stdout, litze(&["demo", "--json"], "").stdout);
    let doc: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(doc["command"], "demo");
    assert_eq!(doc["base"]["status"], "pass");
    let statuses: Vec<&str> = doc["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["result"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["pass", "pass", "fail", "conflicts"]);
}

#[test]
fn json_mode_reports_bad_or_ambiguous_arguments_as_json() {
    for args in [
        &["diagnose", "--budget", "--json"][..],
        &["diagnose", "--budget", "1", "--budget=8", "--json"],
        &["unknown", "--json"],
    ] {
        assert_json_usage(args);
    }
}

#[test]
fn deadline_overflow_cannot_turn_into_a_pass() {
    let mut request = example();
    request["select"] = json!(["agent-b"]);
    request["base"]["config/retry.toml"] = json!(format!("attempts = {}", u64::MAX));
    request["checks"][0]["limit_secs"] = json!(u64::MAX);
    let (code, _, body) = run(&["verify", "--json"], &request);
    assert_eq!(code, 1);
    assert_eq!(body["checks"][0]["status"], "fail");
    assert_eq!(body["accepted"], Value::Null);
}

#[test]
fn both_rename_destinations_are_visible_and_reusable_across_processes() {
    let mut input = json!({
        "version": 1, "base": {"x": "old"},
        "changes": [
            {"name":"a","edits":[{"op":"rename","from":"x","to":"left"}]},
            {"name":"b","edits":[{"op":"rename","from":"x","to":"right"}]},
            {"name":"c","edits":[{"op":"write","path":"x","content":"new"}]}
        ],
        "checks":[{"kind":"contains","path":"left","text":"new"}]
    });
    let (_, _, explanation) = run(&["explain", "conflict", "--json"], &input);
    let dispute = &explanation["conflicts"][0];
    assert_eq!(dispute["kind"], "rename/rename");
    assert_eq!(dispute["sides"][0]["to"], "left");
    assert_eq!(dispute["sides"][1]["to"], "right");
    assert_eq!(dispute["sides"][0]["file_id"], dispute["base"]["file_id"]);
    input["resolutions"] = json!([dispute["choices"][0]]);
    let (code, first, verified) = run(&["verify", "--json"], &input);
    assert_eq!(code, 0, "{first}");
    assert!(verified["evidence_id"].is_string());
    input["changes"].as_array_mut().unwrap().reverse();
    assert_eq!(run(&["verify", "--json"], &input).1, first);
}

#[test]
fn choosing_a_move_can_uncover_a_second_conflict() {
    let mut request = json!({
        "version":1,"base":{"x":"original"},
        "changes":[
            {"name":"a","edits":[{"op":"rename","from":"x","to":"left"}]},
            {"name":"b","edits":[{"op":"rename","from":"x","to":"right"}]},
            {"name":"c","edits":[{"op":"write","path":"left","content":"new"}]}
        ]
    });
    let args = ["compose", "--json"];
    let (_, _, first) = run(&args, &request);
    let pick_move = &first["conflicts"][0]["choices"][0];
    request["resolutions"] = json!([pick_move]);
    let (exit, _, second) = run(&args, &request);
    assert_eq!(exit, 1, "{second}");
    assert_eq!(second["conflicts"][0]["kind"], "path collision");
    let sides = &second["conflicts"][0]["sides"];
    assert_eq!(sides[0]["to"], "left");
    assert!(sides[1].get("to").is_none(), "a new file is not a rename");
    request["resolutions"] = json!([second["conflicts"][0]["choices"][0], pick_move]);
    let (exit, text, doc) = run(&args, &request);
    assert_eq!(exit, 0, "{text}");
    assert_eq!(doc["resolutions"].as_array().unwrap().len(), 2);
    request["resolutions"].as_array_mut().unwrap().reverse();
    assert_eq!(run(&args, &request).1, text);
}

#[test]
fn duplicate_paths_fields_and_revisions_never_overwrite_an_input() {
    for input in [
        r#"{"version":1,"base":{"x":"one","x":"two"},"changes":[{"name":"a","edits":[]}]}"#,
        r#"{"version":1,"base":{},"changes":[{"name":"a","edits":[{"op":"write","path":"x","content":"one","content":"two"}]}]}"#,
        r#"{"version":1,"base":{},"changes":[{"name":"a","edits":[]}],"resolutions":[{"path":"x","choose":"a","conflict":"0000000000000000000000000000000000000000000000000000000000000000","revisions":{"a":"one","a":"two"}}]}"#,
    ] {
        let output = litze(&["compose", "--json"], input);
        assert_eq!(output.status.code(), Some(3), "{input}");
        let doc = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error_code(&doc), "invalid-request");
    }
}

fn replace_path() -> Value {
    json!({"version":1,"base":{"a":"alpha","b":"beta","c":"gamma"},"changes":[
        {"name":"c1","edits":[{"op":"write","path":"a","content":"edited"}]},
        {"name":"c2","edits":[{"op":"delete","path":"a"},{"op":"rename","from":"b","to":"a"}]}
    ]})
}

#[test]
fn two_decisions_for_the_same_path_can_replay_in_either_order() {
    let mut input = replace_path();
    let cmd = ["compose", "--json"];
    let (_, _, one) = run(&cmd, &input);
    let first = &one["conflicts"][0]["choices"][0];
    input["resolutions"] = json!([first]);
    let (exit, _, two) = run(&cmd, &input);
    assert_eq!(exit, 1);
    let second = &two["conflicts"][0]["choices"][0];
    assert_eq!(first["path"], second["path"]);
    assert_eq!(first["revisions"], second["revisions"]);
    assert_ne!(first["conflict"], second["conflict"]);
    input["resolutions"] = json!([second, first]);
    let (exit, text, doc) = run(&cmd, &input);
    assert_eq!(exit, 0, "{text}");
    assert_eq!(doc["resolutions"].as_array().unwrap().len(), 2);
    input["resolutions"] = json!([first, second]);
    assert_eq!(run(&cmd, &input).1, text);
}

#[test]
fn simultaneous_conflicts_at_one_path_keep_their_own_decisions() {
    let mut input = replace_path();
    input["changes"].as_array_mut().unwrap().push(json!({
        "name":"c3","edits":[{"op":"delete","path":"a"},{"op":"rename","from":"c","to":"a"}]
    }));
    let cmd = ["compose", "--json"];
    let (_, _, doc) = run(&cmd, &input);
    let conflicts = &doc["conflicts"];
    assert_eq!(conflicts[0]["kind"], "delete/edit");
    assert_eq!(conflicts[1]["kind"], "path collision");
    let winner = &conflicts[1]["choices"][0];
    input["resolutions"] = json!([winner]);
    let (exit, _, pending) = run(&cmd, &input);
    assert_eq!(exit, 1, "{pending}");
    assert_eq!(pending["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(pending["conflicts"][0]["kind"], "delete/edit");
    let (_, _, explained) = run(&["explain", "conflict", "--json"], &input);
    assert_eq!(explained["conflicts"][0]["submitted"], Value::Null);
    assert_eq!(explained["conflicts"][1]["submitted"]["status"], "current");
    input["resolutions"] = json!([winner, conflicts[0]["choices"][1]]);
    assert_eq!(run(&cmd, &input).0, 0);
}

#[test]
fn the_cli_offers_each_file_even_when_both_belong_to_one_agent() {
    let mut input = json!({"version":1,"base":{"b":"beta","c":"gamma","d":"delta"},"changes":[
        {"name":"c2","edits":[{"op":"rename","from":"c","to":"x"}]},
        {"name":"c3","edits":[{"op":"rename","from":"b","to":"x"},{"op":"rename","from":"d","to":"b"}]}
    ]});
    let cmd = ["compose", "--json"];
    let (_, _, doc) = run(&cmd, &input);
    let first = &doc["conflicts"][0]["choices"][0];
    input["resolutions"] = json!([first]);
    let (_, _, followup) = run(&cmd, &input);
    let collision = &followup["conflicts"][0];
    for side in collision["sides"].as_array().unwrap() {
        if side["file_id"] == collision["base"]["file_id"] {
            assert_eq!(side["content"], "beta");
            assert!(side.get("to").is_none(), "the original file stayed at b");
        } else {
            assert_eq!(side["content"], "delta");
            assert_eq!(side["to"], "b");
        }
    }
    let choices = &collision["choices"];
    assert_eq!(choices.as_array().unwrap().len(), 2);
    assert_ne!(choices[0]["file_id"], choices[1]["file_id"]);
    for choice in choices.as_array().unwrap() {
        assert_eq!(choice["choose"], "c3");
        input["resolutions"] = json!([first, choice]);
        let (exit, text, _) = run(&cmd, &input);
        assert_eq!(exit, 0, "{text}");
    }
}

/// The website replays the CLI offline. Check every selection it offers,
/// including the unchanged base, against the binaries built by this checkout.
#[test]
fn website_replays_the_cli() {
    let mut request = example();
    let mut data = json!({
        "litze": env!("CARGO_PKG_VERSION"), "base": request["base"],
        "verify": {}, "diagnose": {"records": []}
    });
    let changes: Vec<_> = request["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            assert_eq!(change["edits"].as_array().unwrap().len(), 1);
            let edit = &change["edits"][0];
            assert_eq!(edit["op"], "write");
            json!({"name":change["name"],"path":edit["path"],"content":edit["content"]})
        })
        .collect();
    data["changes"] = json!(changes);
    let (exit, _, result) = run(&["diagnose", "--budget", "8", "--json"], &request);
    assert_eq!(exit, 0);
    let diagnosis = &result["diagnosis"];
    for field in [
        "base",
        "full",
        "evaluated",
        "checks_run",
        "complete",
        "untested",
        "minimal_failing",
        "largest_passing",
    ] {
        data["diagnose"][field] = diagnosis[field].clone();
    }
    data["diagnose"]["budget"] = result["budget"].clone();
    let records = diagnosis["records"].as_array().unwrap();
    assert_eq!(records.len(), 8);
    for record in records {
        let mut item = json!({});
        for field in ["changes", "order", "status", "reason"] {
            item[field] = record[field].clone();
        }
        data["diagnose"]["records"]
            .as_array_mut()
            .unwrap()
            .push(item);
        let names = record["changes"].as_array().unwrap();
        if names.is_empty() {
            continue;
        }
        let key = names
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("+");
        request["select"] = record["changes"].clone();
        let (exit, _, verified) = run(&["verify", "--json"], &request);
        assert_eq!(exit, i32::from(record["status"] == "fail"));
        assert_eq!(verified["checks"].as_array().unwrap().len(), 1);
        assert_eq!(verified["checks"][0]["name"], "deadline");
        assert_eq!(verified["checks"][0]["status"], verified["status"]);
        let paths: Vec<_> = verified["candidate"]["edits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|edit| &edit["path"])
            .collect();
        data["verify"][&key] = json!({
            "status":verified["status"],"detail":verified["checks"][0]["detail"],
            "accepted":verified["accepted"].is_string(),"paths":paths
        });
    }
    let generated = format!(
        "// Generated from litze example, verify and diagnose. Run mise run site-demo to refresh.\nwindow.LITZE_DEMO = {data};\n"
    );
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("site/demo-data.js");
    if std::env::var("LITZE_UPDATE_SITE_DEMO").as_deref() == Ok("1") {
        std::fs::write(&path, &generated).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        generated,
        "Run mise run site-demo and review the new output"
    );
}
