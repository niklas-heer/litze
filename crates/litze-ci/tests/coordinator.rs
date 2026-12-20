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
