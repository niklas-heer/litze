//! Operator policies select one named check without touching the candidate.
#![cfg(feature = "morrow")]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use litze::{Candidate, Snapshot, compose};
use litze_ci::policy::{Record, Selector, replay, select, select_snapshot};
use litze_ci::{Plan, Recipe};
use serde_json::json;

const BY_PATH: &str = r#"
extern fn changed(path: String) -> Bool

pub fn select() -> String {
    if changed("src/app.rs") { "full" } else { "docs" }
}
"#;

const BY_COUNT: &str = r#"
extern fn revision_count() -> Int

pub fn select() -> String {
    if revision_count() >= 2 { "full" } else { "docs" }
}
"#;

const MISSING: &str = r#"
pub fn select() -> String {
    "missing"
}
"#;

const CONSTANT: &str = r#"
pub fn select() -> String {
    "docs"
}
"#;

fn recipe(needle: &str) -> Recipe {
    Recipe::File {
        path: "README.md".into(),
        contains: vec![needle.into()],
        excludes: vec![],
    }
}

fn selector(source: &str, grants: &[&str]) -> Selector {
    Selector {
        source: source.into(),
        grants: grants.iter().map(|grant| (*grant).to_owned()).collect(),
        fuel: 100_000,
        memory: 1024 * 1024,
        checks: BTreeMap::from([
            ("docs".to_owned(), recipe("hello")),
            ("full".to_owned(), recipe("hello world")),
        ]),
    }
}

fn base() -> Snapshot {
    Snapshot::new([
        ("README.md", "hello world"),
        ("src/app.rs", "fn main() {}"),
        ("docs/old.md", "old"),
        ("docs/gone.md", "gone"),
    ])
}

/// One draft edits, renames and deletes docs. The optional second draft edits code.
fn candidate(code: bool, reverse: bool) -> Candidate {
    let base = base();
    let mut docs = base.fork("docs");
    docs.write("README.md", "hello world, again");
    docs.rename("docs/old.md", "docs/new.md").unwrap();
    docs.delete("docs/gone.md").unwrap();
    let mut changes = vec![docs.change()];
    if code {
        let mut app = base.fork("app");
        app.write("src/app.rs", "fn main() { run() }");
        changes.push(app.change());
    }
    if reverse {
        changes.reverse();
    }
    compose(&base, &changes).unwrap()
}

fn fingerprint(candidate: &Candidate) -> (String, Vec<String>) {
    (
        candidate.id().to_string(),
        candidate
            .edits()
            .map(|(path, edit)| format!("{path} {edit:?}"))
            .collect(),
    )
}

fn error_text(result: io::Result<(Plan, Record)>) -> String {
    let error = result.unwrap_err();
    error.to_string().to_lowercase()
}

#[test]
fn selects_by_changed_path_and_binds_the_record_into_the_plan() {
    let policy = selector(BY_PATH, &["changed"]);
    let (plan, record) = select(&candidate(true, false), &policy).unwrap();
    assert_eq!(record.selected, "full");
    assert_eq!(plan.recipe(), &recipe("hello world"));
    assert_eq!(plan.selection(), Some(record.id));
    assert_eq!(record.format, 1);
    assert_eq!(record.engine, morrow::VERSION);
    assert!(record.fuel_used > 0 && record.fuel_used <= policy.fuel);
    assert_eq!(
        record.paths,
        [
            "README.md",
            "docs/gone.md",
            "docs/new.md",
            "docs/old.md",
            "src/app.rs"
        ]
    );
    // The policy grant withheld revision_count, so the count is not exposed.
    assert_eq!(record.revisions, 0);
    replay(&record).unwrap();

    let (docs_plan, docs) = select(&candidate(false, false), &policy).unwrap();
    assert_eq!(docs.selected, "docs");
    assert_eq!(docs_plan.recipe(), &recipe("hello"));
    replay(&docs).unwrap();

    // A bound plan is a different plan from the same unbound recipe.
    let unbound = Plan::new(&candidate(true, false), recipe("hello world")).unwrap();
    assert_eq!(unbound.selection(), None);
    assert_ne!(unbound.id(), plan.id());
}

#[test]
fn record_json_has_exactly_the_documented_fields_and_round_trips() {
    let (_, record) = select(&candidate(true, false), &selector(BY_PATH, &["changed"])).unwrap();
    let value = serde_json::to_value(&record).unwrap();
    let keys: BTreeSet<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "format",
            "engine",
            "selector",
            "candidate",
            "paths",
            "revisions",
            "selected",
            "fuel_used",
            "id"
        ])
    );
    let back: Record = serde_json::from_value(value.clone()).unwrap();
    replay(&back).unwrap();

    let mut extra = value.clone();
    extra["surprise"] = json!(true);
    assert!(serde_json::from_value::<Record>(extra).is_err());
    let mut nested = value;
    nested["selector"]["surprise"] = json!(true);
    assert!(serde_json::from_value::<Record>(nested).is_err());
}

#[test]
fn evaluation_is_deterministic_and_independent_of_draft_order() {
    let policy = selector(BY_PATH, &["changed", "revision_count"]);
    let (plan_a, a) = select(&candidate(true, false), &policy).unwrap();
    let (plan_b, b) = select(&candidate(true, true), &policy).unwrap();
    let (plan_c, c) = select(&candidate(true, false), &policy).unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(a.id, c.id);
    assert_eq!(a.fuel_used, c.fuel_used);
    assert_eq!(a.revisions, 2);
    assert_eq!(plan_a.id(), plan_b.id());
    assert_eq!(plan_a.id(), plan_c.id());
}

#[test]
fn revision_count_is_exposed_only_when_granted() {
    let (_, two) = select(
        &candidate(true, false),
        &selector(BY_COUNT, &["revision_count"]),
    )
    .unwrap();
    assert_eq!(two.revisions, 2);
    assert_eq!(two.paths, Vec::<String>::new());
    assert_eq!(two.selected, "full");
    replay(&two).unwrap();
    let (_, one) = select(
        &candidate(false, false),
        &selector(BY_COUNT, &["revision_count"]),
    )
    .unwrap();
    assert_eq!(one.revisions, 1);
    assert_eq!(one.selected, "docs");
}

#[test]
fn snapshot_baseline_sees_no_paths_and_no_revisions() {
    let policy = selector(BY_PATH, &["changed", "revision_count"]);
    let (plan, record) = select_snapshot(&base(), &policy).unwrap();
    assert_eq!(record.selected, "docs");
    assert_eq!(record.paths, Vec::<String>::new());
    assert_eq!(record.revisions, 0);
    assert_eq!(plan.selection(), Some(record.id));
    assert_eq!(plan.candidate(), litze::CandidateId::for_snapshot(&base()));
    replay(&record).unwrap();
}

#[test]
fn policy_registry_and_limit_changes_change_the_plan_even_with_the_same_outcome() {
    let draft = candidate(true, false);
    let policy = selector(BY_PATH, &["changed"]);
    let (plan, record) = select(&draft, &policy).unwrap();

    let mut stale = policy.clone();
    stale.checks.insert("docs".into(), recipe("hello w"));
    let mut added = policy.clone();
    added.checks.insert("lint".into(), recipe("hello"));
    let mut source = policy.clone();
    source.source.push_str("\n// reviewed\n");
    let mut grants = policy.clone();
    grants.grants.insert("revision_count".into());
    let mut fuel = policy.clone();
    fuel.fuel += 1;
    let mut memory = policy.clone();
    memory.memory += 1;

    for changed in [stale, added, source, grants, fuel, memory] {
        let (other_plan, other) = select(&draft, &changed).unwrap();
        assert_eq!(other.selected, record.selected);
        assert_eq!(other_plan.recipe(), plan.recipe());
        assert_ne!(other.id, record.id, "{changed:?}");
        assert_ne!(other_plan.id(), plan.id(), "{changed:?}");
    }

    // A changed selected recipe also changes both identities.
    let mut swapped = policy;
    swapped.checks.insert("full".into(), recipe("world"));
    let (other_plan, other) = select(&draft, &swapped).unwrap();
    assert_ne!(other.id, record.id);
    assert_ne!(other_plan.id(), plan.id());
}

#[test]
fn replay_rejects_every_tampered_field() {
    let (_, record) = select(
        &candidate(true, false),
        &selector(BY_PATH, &["changed", "revision_count"]),
    )
    .unwrap();
    replay(&record).unwrap();

    let mut tampered: Vec<(&str, Record)> = Vec::new();
    let mut r = record.clone();
    r.format = 2;
    tampered.push(("format", r));
    let mut r = record.clone();
    r.engine = "0.0.0".into();
    tampered.push(("engine", r));
    let mut r = record.clone();
    r.selected = "docs".into();
    tampered.push(("selected", r));
    let mut r = record.clone();
    r.fuel_used += 1;
    tampered.push(("fuel", r));
    let mut r = record.clone();
    r.revisions = 7;
    tampered.push(("revisions", r));
    let mut r = record.clone();
    r.paths.retain(|path| path != "src/app.rs");
    tampered.push(("paths", r));
    let mut r = record.clone();
    r.paths.reverse();
    tampered.push(("order", r));
    let mut r = record.clone();
    r.candidate = litze::CandidateId::for_snapshot(&base());
    tampered.push(("candidate", r));
    let mut r = record.clone();
    r.selector.checks.insert("full".into(), recipe("hello"));
    tampered.push(("recipe", r));
    let mut r = record.clone();
    r.selector.source = BY_PATH.replace("\"full\"", "\"docs\"");
    tampered.push(("source", r));
    let mut r = record.clone();
    r.id = litze::BlobId::from_bytes([7; 32]);
    tampered.push(("id", r));
    for (field, record) in &tampered {
        assert!(replay(record).is_err(), "tampered {field} replayed");
    }
}

#[test]
fn invalid_selectors_are_rejected_before_running() {
    let draft = candidate(true, false);
    let good = selector(BY_PATH, &["changed"]);
    let mut cases: Vec<(&str, Selector)> = Vec::new();
    let mut s = good.clone();
    s.grants.insert("network".into());
    cases.push(("grant", s));
    let mut s = good.clone();
    s.checks.clear();
    cases.push(("empty", s));
    for name in ["", "has space", "dot.name", "ü", &"x".repeat(65)] {
        let mut s = good.clone();
        s.checks.insert(name.to_owned(), recipe("hello"));
        cases.push(("name", s));
    }
    let mut s = good.clone();
    s.fuel = 0;
    cases.push(("fuel", s));
    let mut s = good.clone();
    s.fuel = 1_000_001;
    cases.push(("fuel", s));
    let mut s = good.clone();
    s.memory = 0;
    cases.push(("memory", s));
    let mut s = good.clone();
    s.memory = 8 * 1024 * 1024 + 1;
    cases.push(("memory", s));
    let mut s = good.clone();
    s.source.push_str(&" ".repeat(16 * 1024));
    cases.push(("source", s));
    for (what, selector) in cases {
        let error = select(&draft, &selector).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{what}: {error}");
        assert!(select_snapshot(&base(), &selector).is_err(), "{what}");
    }

    // Boundary values are accepted.
    let mut edge = good;
    edge.checks.insert("a".into(), recipe("hello"));
    edge.checks.insert("x".repeat(64), recipe("hello"));
    edge.checks.insert("A-z_09".into(), recipe("hello"));
    edge.fuel = 1_000_000;
    edge.memory = 8 * 1024 * 1024;
    select(&draft, &edge).unwrap();
}

#[test]
fn unknown_selection_runs_nothing() {
    let error = error_text(select(&candidate(true, false), &selector(MISSING, &[])));
    assert!(error.contains("unknown check"), "{error}");
}

#[test]
fn capabilities_must_be_granted_even_when_unused() {
    let draft = candidate(true, false);
    for grants in [&[][..], &["revision_count"][..]] {
        let error = error_text(select(&draft, &selector(BY_PATH, grants)));
        assert!(error.contains("capability"), "{grants:?}: {error}");
    }
    let unused = format!("extern fn revision_count() -> Int\n{CONSTANT}");
    let error = error_text(select(&draft, &selector(&unused, &["changed"])));
    assert!(error.contains("capability"), "{error}");

    let unknown = format!("extern fn read_file(path: String) -> String\n{CONSTANT}");
    let all = ["changed", "revision_count"];
    assert!(select(&draft, &selector(&unknown, &all)).is_err());
    let wrong = format!("extern fn changed(path: String) -> Int\n{CONSTANT}");
    assert!(select(&draft, &selector(&wrong, &all)).is_err());

    // No grants and no externs is fine.
    let (_, record) = select(&draft, &selector(CONSTANT, &[])).unwrap();
    assert_eq!(record.selected, "docs");
    assert_eq!(record.paths, Vec::<String>::new());
    assert_eq!(record.revisions, 0);
    replay(&record).unwrap();
}

#[test]
fn budget_errors_and_traps_leave_the_candidate_unchanged() {
    let draft = candidate(true, false);
    let before = fingerprint(&draft);

    let mut starved = selector(BY_PATH, &["changed"]);
    starved.fuel = 1;
    let error = error_text(select(&draft, &starved));
    assert!(error.contains("fuel"), "{error}");

    let mut tiny = selector(BY_PATH, &["changed"]);
    tiny.memory = 1;
    let error = error_text(select(&draft, &tiny));
    assert!(error.contains("memory"), "{error}");

    let deep = r#"
fn down(n: Int) -> Int {
    down(n + 1)
}

pub fn select() -> String {
    if down(0) > 0 { "full" } else { "docs" }
}
"#;
    assert!(select(&draft, &selector(deep, &[])).is_err());
    assert!(select(&draft, &selector("pub fn select() -> Int { 1 }", &[])).is_err());
    assert!(select(&draft, &selector("not morrow", &[])).is_err());

    assert_eq!(fingerprint(&draft), before);
    let (_, record) = select(&draft, &selector(BY_PATH, &["changed"])).unwrap();
    assert_eq!(record.selected, "full");
}

#[test]
fn record_size_and_path_limits_are_enforced() {
    let base = Snapshot::new([("README.md", "hello world")]);
    let mut many = base.fork("many");
    for index in 0..10_001 {
        many.write(format!("f/{index}"), "x");
    }
    let draft = compose(&base, &[many.change()]).unwrap();
    let mut invalid = selector(BY_PATH, &["changed"]);
    invalid.fuel = 0;
    assert!(error_text(select(&draft, &invalid)).contains("fuel"));
    let error = select(&draft, &selector(BY_PATH, &["changed"])).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    // Without the changed grant the paths are never copied.
    let (_, record) = select(&draft, &selector(CONSTANT, &[])).unwrap();
    assert_eq!(record.paths, Vec::<String>::new());

    let mut huge = selector(CONSTANT, &[]);
    for index in 0..40_000 {
        huge.checks
            .insert(format!("c{index}"), recipe(&"y".repeat(100)));
    }
    let error = select(&draft, &huge).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
}

#[test]
fn every_draft_subset_respects_its_exact_fuel_boundary() {
    // Independent rule: an API edit or multiple drafts require the full check.
    let rule = selector(
        r#"
extern fn changed(path: String) -> Bool
extern fn revision_count() -> Int
pub fn select() -> String uses [changed, revision_count] {
    if changed("src/app.rs") || revision_count() > 1 { "full" } else { "docs" }
}
"#,
        &["changed", "revision_count"],
    );
    let base = base();
    for mask in 0u8..8 {
        let changes: Vec<_> = ["src/app.rs", "guide", "notes"]
            .into_iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, path)| {
                let mut workspace = base.fork(path);
                workspace.write(path, "updated");
                workspace.change()
            })
            .collect();
        let candidate = (!changes.is_empty()).then(|| compose(&base, &changes).unwrap());
        let evaluate = |selector: &Selector| match candidate.as_ref() {
            Some(c) => select(c, selector),
            None => select_snapshot(&base, selector),
        };
        let (original, observed) = evaluate(&rule).unwrap();
        let expected = if mask & 1 != 0 || mask.count_ones() > 1 {
            "full"
        } else {
            "docs"
        };
        assert_eq!(observed.selected, expected, "mask {mask}");
        let mut budget = rule.clone();
        budget.fuel = observed.fuel_used;
        let (_, exact) = evaluate(&budget).unwrap();
        replay(&exact).unwrap();
        assert_eq!(exact.selected, expected);
        budget.fuel -= 1;
        assert!(error_text(evaluate(&budget)).contains("fuel"));
        budget = rule.clone();
        budget.grants.remove("changed");
        assert!(error_text(evaluate(&budget)).contains("capability"));
        let (retried, again) = evaluate(&rule).unwrap();
        assert_eq!(retried.id(), original.id());
        assert_eq!(again.id, observed.id);
    }
}

#[test]
fn the_compact_record_limit_includes_the_digest_and_result() {
    const LIMIT: usize = 4 * 1024 * 1024;
    let base = base();
    let mut rules = selector(CONSTANT, &[]);
    rules.checks.insert("extra".into(), recipe(""));
    let (_, small) = select_snapshot(&base, &rules).unwrap();
    let fill = LIMIT - serde_json::to_vec(&small).unwrap().len();
    rules
        .checks
        .insert("extra".into(), recipe(&"x".repeat(fill)));
    let (_, exact) = select_snapshot(&base, &rules).unwrap();
    assert_eq!(serde_json::to_vec(&exact).unwrap().len(), LIMIT);
    replay(&exact).unwrap();
    rules
        .checks
        .insert("extra".into(), recipe(&"x".repeat(fill + 1)));
    assert!(error_text(select_snapshot(&base, &rules)).contains("4 mib"));

    // An oversized registry is rejected before the compiler sees bad source.
    rules.source = "invalid script".into();
    rules
        .checks
        .insert("extra".into(), recipe(&"x".repeat(LIMIT)));
    assert!(error_text(select_snapshot(&base, &rules)).contains("4 mib"));
}

#[test]
fn long_return_values_do_not_flood_diagnostics() {
    let source = format!(r#"pub fn select() -> String {{ "{}" }}"#, "é".repeat(4096));
    let message = error_text(select_snapshot(&base(), &selector(&source, &[])));
    assert!(message.contains("check name") && message.len() < 200);
}
