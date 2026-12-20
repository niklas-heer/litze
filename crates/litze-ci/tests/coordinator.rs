//! Exercise the real CLI with stored, conflicting drafts and operator policy.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use litze::{ComposeError, Snapshot, compose};
use litze_store::{Disk, Store};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn call(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_litze-ci"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}
fn ok(dir: &Path, args: &[&str]) -> Value {
    let output = call(dir, args);
    assert!(output.status.success(), "{args:?} {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
fn denied(dir: &Path, args: &[&str]) {
    let output = call(dir, args);
    assert!(!output.status.success(), "{args:?} {output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!output.stderr.is_empty(), "{output:?}");
}
fn save(dir: &Path, name: &str, data: &Value) {
    fs::write(dir.join(name), serde_json::to_vec(data).unwrap()).unwrap();
}

fn fixture(dir: &Path) -> Value {
    fs::create_dir(dir.join("store")).unwrap();
    fs::create_dir(dir.join("live")).unwrap();
    let mut store = Store::new(Disk::open(dir.join("store")).unwrap());
    let base = Snapshot::new([("routing", "old")]);
    let tree = store.put_snapshot(&base).unwrap();
    let mut a = base.fork("visitor");
    a.write("routing", "request_id");
    let mut b = base.fork("maintainer");
    b.write("routing", b"order_id\x00\xff");
    let changes = [a.change(), b.change()];
    let ids = changes.each_ref().map(|c| store.put_revision(c).unwrap());
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &changes) else {
        unreachable!()
    };
    let decision = store
        .put_decision(&conflicts[0].choose("maintainer").unwrap())
        .unwrap();
    json!({"base":tree,"revisions":ids,"decisions":[decision],
        "recipe":{"kind":"file","path":"routing","contains":["order_id"],"excludes":["request_id"]}})
}

#[test]
fn promotion_retries_without_source_and_requires_the_approved_worker_and_plan() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut job = fixture(dir);
    save(dir, "job", &job);
    let plan = ok(dir, &["plan", "store", "job"]);
    job["revisions"].as_array_mut().unwrap().reverse();
    save(dir, "job", &job);
    assert_eq!(ok(dir, &["plan", "store", "job"]), plan);
    let run = ok(dir, &["run", "store", "job", "local"]);
    assert_eq!(run["plan"], plan["plan"]);
    let mut policy =
        json!({"worker":"local","plan":plan["plan"],"previous":"empty","target":"live"});
    save(dir, "policy", &policy);
    let ticket = ok(dir, &["stage", "store", "job", "policy"]);
    assert_eq!(ticket["artifact"], run["artifact"]);
    assert_eq!(ticket, ok(dir, &["stage", "store", "job", "policy"]));
    let id = ticket["id"].as_str().unwrap();
    assert_eq!(ok(dir, &["current", "live"]), Value::Null);
    denied(dir, &["cat", "live"]);
    job["recipe"]["excludes"] = json!(["forbidden"]);
    save(dir, "job", &job);
    let other = ok(dir, &["plan", "store", "job"]);
    assert_ne!(other["plan"], plan["plan"]);
    denied(dir, &["stage", "store", "job", "policy"]);
    fs::remove_dir_all(dir.join("store")).unwrap();
    let promote = ["promote", "policy", id];
    policy["worker"] = json!("ssh:reviewer");
    save(dir, "policy", &policy);
    denied(dir, &promote);
    policy["worker"] = json!("local");
    policy["plan"] = other["plan"].clone();
    save(dir, "policy", &policy);
    denied(dir, &promote);
    assert_eq!(ok(dir, &["current", "live"]), Value::Null);
    policy["plan"] = plan["plan"].clone();
    save(dir, "policy", &policy);
    assert_eq!(ok(dir, &promote), ticket);
    // Drop the reply. A different process retries with only the target and policy.
    assert_eq!(ok(dir, &promote), ticket);
    assert_eq!(ok(dir, &["current", "live"]), ticket);
    let output = call(dir, &["cat", "live"]);
    assert!(output.status.success());
    assert_eq!(output.stdout, b"order_id\x00\xff");
}

#[test]
fn visitor_cannot_supply_a_result_or_reuse_passes_from_another_candidate() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut job = fixture(dir);
    save(dir, "job", &job);
    let passing = ok(dir, &["run", "store", "job", "local"]);
    let policy =
        json!({"worker":"local","plan":passing["plan"],"previous":"empty","target":"live"});
    save(dir, "policy", &policy);
    job["decisions"] = json!([]);
    save(dir, "job", &job);
    denied(dir, &["plan", "store", "job"]);
    job["revisions"].as_array_mut().unwrap().truncate(1);
    save(dir, "job", &job);
    let visitor = ok(dir, &["plan", "store", "job"]);
    assert_ne!(visitor["plan"], passing["plan"]);
    denied(dir, &["stage", "store", "job", "policy"]);
    denied(dir, &["run", "store", "job", "local"]);
    let mut current_policy = policy;
    current_policy["plan"] = visitor["plan"].clone();
    save(dir, "policy", &current_policy);
    denied(dir, &["stage", "store", "job", "policy"]);
    job["result"] = passing.clone();
    save(dir, "job", &job);
    denied(dir, &["plan", "store", "job"]);
    // Even the digest printed by the trusted preview is not a staged ticket.
    denied(
        dir,
        &["promote", "policy", passing["artifact"].as_str().unwrap()],
    );
    assert_eq!(ok(dir, &["current", "live"]), Value::Null);
}

#[test]
fn active_release_survives_an_interrupted_upgrade_and_late_retry() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut job = fixture(dir);
    save(dir, "job", &job);
    let first = ok(dir, &["plan", "store", "job"]);
    let mut policy =
        json!({"worker":"local","plan":first["plan"],"previous":"empty","target":"live"});
    save(dir, "first", &policy);
    let original = ok(dir, &["stage", "store", "job", "first"]);
    let old = ["promote", "first", original["id"].as_str().unwrap()];
    assert_eq!(ok(dir, &old), original);
    job["revisions"] = json!([]);
    job["decisions"] = json!([]);
    job["recipe"]["contains"] = json!(["old"]);
    save(dir, "job", &job);
    policy["plan"] = ok(dir, &["plan", "store", "job"])["plan"].clone();
    policy["previous"] = original["id"].clone();
    save(dir, "next", &policy);
    let new = ok(dir, &["stage", "store", "job", "next"]);
    assert_eq!(ok(dir, &["current", "live"]), original);
    assert_eq!(call(dir, &["cat", "live"]).stdout, b"order_id\x00\xff");
    fs::remove_dir_all(dir.join("store")).unwrap();
    let activate = ["promote", "next", new["id"].as_str().unwrap()];
    assert_eq!(ok(dir, &activate), new);
    denied(dir, &old);
    assert_eq!(ok(dir, &activate), new);
    assert_eq!(call(dir, &["cat", "live"]).stdout, b"old");
    assert_eq!(ok(dir, &["current", "live"]), new);
}

#[cfg(feature = "morrow")]
fn scripted(dir: &Path) -> Value {
    fs::create_dir(dir.join("ops")).unwrap();
    fs::write(
        dir.join("ops/routing.mr"),
        include_str!("../examples/routing.mr"),
    )
    .unwrap();
    let mut job = fixture(dir);
    let retry = job.as_object_mut().unwrap().remove("recipe").unwrap();
    job["selector"] = json!({
        "script":"routing.mr", "grants":["changed"], "fuel":10000, "memory":1_048_576,
        "checks":{"retry":retry, "basic":{"kind":"file","path":"routing","contains":["old"],"excludes":[]}}
    });
    job
}

#[cfg(feature = "morrow")]
#[test]
fn a_live_selection_binds_approval_and_replays_offline() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let job = scripted(dir);
    let mut baseline = job.clone();
    baseline["revisions"] = json!([]);
    baseline["decisions"] = json!([]);
    save(dir, "ops/job", &baseline);
    let plan = ["plan", "store", "ops/job"];
    assert_eq!(ok(dir, &plan)["selection"]["selected"], "basic");

    save(dir, "ops/job", &job);
    let original = ok(dir, &plan);
    assert_eq!(original["selection"]["selected"], "retry");
    assert_eq!(original["selection"]["paths"], json!(["routing"]));
    assert_eq!(original["recipe"], job["selector"]["checks"]["retry"]);
    let run = ok(dir, &["run", "store", "ops/job", "local"]);
    assert_eq!(run["plan"], original["plan"]);
    save(dir, "record", &original["selection"]);
    save(
        dir,
        "approval",
        &json!({"worker":"local","plan":original["plan"],"previous":"empty","target":"live"}),
    );
    let stage = ["stage", "store", "ops/job", "approval"];
    let receipt = ok(dir, &stage);
    assert_eq!(receipt["artifact"], run["artifact"]);

    // Identical choice and recipe, different policy source.
    fs::write(
        dir.join("ops/routing.mr"),
        r#"pub fn select() -> String { "retry" }"#,
    )
    .unwrap();
    let revised = ok(dir, &plan);
    assert_eq!(original["recipe"], revised["recipe"]);
    assert_ne!(original["plan"], revised["plan"]);
    denied(dir, &stage);
    assert_eq!(ok(dir, &["current", "live"]), Value::Null);
    fs::remove_dir_all(dir.join("store")).unwrap();
    fs::remove_dir_all(dir.join("ops")).unwrap();
    let replayed = ok(dir, &["replay", "record"]);
    assert_eq!(replayed["replayed"], original["selection"]["id"]);
    assert_eq!(replayed["selected"], "retry");
    let mut forged = original["selection"].clone();
    forged["selected"] = json!("basic");
    save(dir, "record", &forged);
    denied(dir, &["replay", "record"]);
    assert_eq!(ok(dir, &["current", "live"]), Value::Null);
}

#[cfg(feature = "morrow")]
#[test]
fn failed_selection_creates_no_target_state() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let job = scripted(dir);
    save(dir, "ops/job", &job);
    let plan = ["plan", "store", "ops/job"];
    let good = ok(dir, &plan);
    save(
        dir,
        "approval",
        &json!({"worker":"local","plan":good["plan"],"previous":"empty","target":"live"}),
    );
    for (field, bad) in [
        ("grants", json!([])),
        ("fuel", json!(1)),
        ("memory", json!(1)),
        ("script", json!("../ops/routing.mr")),
        ("script", json!("/does/not/exist")),
        (
            "checks",
            json!({"basic":job["selector"]["checks"]["basic"]}),
        ),
    ] {
        let mut other = job.clone();
        other["selector"][field] = bad;
        save(dir, "ops/job", &other);
        denied(dir, &plan);
        denied(dir, &["stage", "store", "ops/job", "approval"]);
        assert_eq!(fs::read_dir(dir.join("live")).unwrap().count(), 0);
    }
    let mut mixed = job.clone();
    mixed["recipe"] = job["selector"]["checks"]["basic"].clone();
    save(dir, "ops/job", &mixed);
    denied(dir, &plan);
    mixed["selector"] = Value::Null;
    save(dir, "ops/job", &mixed);
    denied(dir, &plan);
    save(dir, "ops/job", &job);
    assert_eq!(ok(dir, &plan), good);
}

#[cfg(feature = "morrow")]
#[test]
fn oversized_utf8_script_reports_size_before_decoding() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    save(dir, "ops/job", &scripted(dir));
    fs::write(
        dir.join("ops/routing.mr"),
        format!("{}é", " ".repeat(16 * 1024)),
    )
    .unwrap();
    let output = call(dir, &["plan", "store", "ops/job"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("exceeds 16 KiB"));
}
