//! Automatic subset diagnosis under a check budget.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use litze::diagnosis::{Diagnosis, DiagnosisError, Status, diagnose};
use litze::{Change, Check, Snapshot, View};

const RETRY: &str = "config/retry.toml";
const HTTP: &str = "config/http.toml";
const DOCS: &str = "docs/retry.md";
const LIMIT: &str = "config/limit";

fn number(view: &dyn View, path: &str, default: u64) -> u64 {
    view.read_str(path)
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(default)
}

/// attempts x timeout must stay within the limit (6 unless overridden).
fn deadline(calls: &Arc<AtomicUsize>) -> Check {
    let calls = Arc::clone(calls);
    Check::new("deadline", move |view| {
        calls.fetch_add(1, Ordering::Relaxed);
        let total = number(view, RETRY, 0) * number(view, HTTP, 0);
        let limit = number(view, LIMIT, 6);
        if total <= limit {
            Ok(())
        } else {
            Err(format!("{total}s exceeds {limit}s"))
        }
    })
}

fn retry_base() -> Snapshot {
    Snapshot::new([(RETRY, "2"), (HTTP, "2"), (DOCS, "Retries twice.")])
}

/// A raises attempts, B raises the timeout, C edits unrelated docs.
fn retry_changes(base: &Snapshot) -> Vec<Change> {
    let mut a = base.fork("a");
    a.write(RETRY, "3");
    let mut b = base.fork("b");
    b.write(HTTP, "3");
    let mut c = base.fork("c");
    c.write(DOCS, "Retries three times.");
    vec![a.change(), b.change(), c.change()]
}

fn run(base: &Snapshot, changes: &[Change], budget: usize) -> (Diagnosis, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let check = deadline(&calls);
    let report = diagnose(base, changes, &check, budget).unwrap();
    (report, calls.load(Ordering::Relaxed))
}

fn sel(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

fn status_of(report: &Diagnosis, names: &[&str]) -> Option<Status> {
    report
        .records
        .iter()
        .find(|r| r.changes == sel(names))
        .map(|r| r.status)
}

#[test]
fn all_eight_selections_isolate_the_interacting_pair() {
    let base = retry_base();
    let (report, calls) = run(&base, &retry_changes(&base), 8);

    assert!(report.complete);
    assert_eq!(report.evaluated, 8);
    assert_eq!(report.checks_run, 8);
    assert_eq!(calls, 8);
    assert_eq!(report.total, Some(8));
    assert_eq!(report.untested, Some(0));
    assert_eq!(report.untested_by_size, Some(vec![0, 0, 0, 0]));
    assert_eq!(report.conflicting, Some(0));
    assert_eq!(report.base, Some(Status::Pass));
    assert_eq!(report.full, Some(Status::Fail));

    let listed: Vec<(Vec<String>, Status)> = report
        .records
        .iter()
        .map(|r| (r.changes.clone(), r.status))
        .collect();
    assert_eq!(
        listed,
        [
            (sel(&[]), Status::Pass),
            (sel(&["a"]), Status::Pass),
            (sel(&["b"]), Status::Pass),
            (sel(&["c"]), Status::Pass),
            (sel(&["a", "b"]), Status::Fail),
            (sel(&["a", "c"]), Status::Pass),
            (sel(&["b", "c"]), Status::Pass),
            (sel(&["a", "b", "c"]), Status::Fail),
        ]
    );
    let ab = &report.records[4];
    assert_eq!(ab.reason.as_deref(), Some("9s exceeds 6s"));
    assert_eq!(ab.conflicts.len(), 0);
    assert_eq!(report.records[0].reason, None);

    assert_eq!(report.minimal_failing, [sel(&["a", "b"])]);
    assert_eq!(report.largest_passing, [sel(&["a", "c"]), sel(&["b", "c"])]);
    assert_eq!(report.possible_minimal_failing.len(), 0);
    assert_eq!(report.possible_largest_passing.len(), 0);
    assert_eq!(report.next.len(), 0);
    assert!(report.notes.iter().any(|n| n.starts_with("complete")));

    // Evaluation order starts with the full selection, then the base.
    let first: Vec<&Vec<String>> = {
        let mut by_order: Vec<_> = report.records.iter().collect();
        by_order.sort_by_key(|r| r.order);
        by_order.iter().take(2).map(|r| &r.changes).collect()
    };
    assert_eq!(first, [&sel(&["a", "b", "c"]), &sel(&[])]);
}

#[test]
fn a_zero_budget_runs_nothing_and_claims_nothing() {
    let base = retry_base();
    let (report, calls) = run(&base, &retry_changes(&base), 0);
    assert_eq!(calls, 0);
    assert_eq!(report.evaluated, 0);
    assert_eq!(report.records.len(), 0);
    assert!(!report.complete);
    assert_eq!(report.base, None);
    assert_eq!(report.full, None);
    assert_eq!(report.untested, Some(8));
    assert_eq!(report.untested_by_size, Some(vec![1, 3, 3, 1]));
    assert_eq!(report.minimal_failing.len(), 0);
    assert_eq!(report.possible_minimal_failing.len(), 0);
    assert_eq!(report.largest_passing.len(), 0);
    assert_eq!(report.possible_largest_passing.len(), 0);
    assert_eq!(report.next[0], sel(&["a", "b", "c"]));
    assert_eq!(report.next[1], sel(&[]));
    assert!(report.notes.iter().any(|n| n.contains("budget is zero")));
}

#[test]
fn partial_budgets_keep_claims_qualified() {
    let base = retry_base();
    let changes = retry_changes(&base);

    let (one, _) = run(&base, &changes, 1);
    assert_eq!(one.full, Some(Status::Fail));
    assert_eq!(one.minimal_failing.len(), 0);
    assert_eq!(one.possible_minimal_failing, [sel(&["a", "b", "c"])]);
    assert_eq!(one.untested, Some(7));

    // Six selections: the pair is found but {b} is still untested, so it is
    // only a possible minimal failure. Both two-change passes are proven
    // largest because their only superset fails.
    let (six, calls) = run(&base, &changes, 6);
    assert_eq!(calls, 6);
    assert!(!six.complete);
    assert_eq!(six.untested, Some(2));
    assert_eq!(six.untested_by_size, Some(vec![0, 2, 0, 0]));
    assert_eq!(six.minimal_failing.len(), 0);
    assert_eq!(six.possible_minimal_failing, [sel(&["a", "b"])]);
    assert_eq!(six.largest_passing, [sel(&["a", "c"]), sel(&["b", "c"])]);
    assert_eq!(six.next[0], sel(&["b"]));
    assert!(six.notes.iter().any(|n| n.starts_with("incomplete")));

    let (seven, _) = run(&base, &changes, 7);
    assert_eq!(seven.minimal_failing, [sel(&["a", "b"])]);
    assert_eq!(seven.untested, Some(1));
    assert_eq!(seven.next, [sel(&["c"])]);
}

#[test]
fn every_budget_is_honoured_and_claims_hold_against_the_full_answer() {
    let base = retry_base();
    let changes = retry_changes(&base);
    let (truth, _) = run(&base, &changes, 8);
    for budget in 0..=10 {
        let (report, calls) = run(&base, &changes, budget);
        assert!(report.evaluated <= budget, "budget {budget}");
        assert_eq!(report.checks_run, calls);
        assert!(calls <= budget);
        assert_eq!(report.complete, budget >= 8);
        assert_eq!(report.untested, Some(8 - report.evaluated as u64));
        let by_size: u64 = report.untested_by_size.as_ref().unwrap().iter().sum();
        assert_eq!(Some(by_size), report.untested);
        for record in &report.records {
            assert_eq!(
                Some(record.status),
                status_of(&truth, &str_refs(&record.changes))
            );
        }
        for proven in &report.minimal_failing {
            assert!(truth.minimal_failing.contains(proven), "budget {budget}");
        }
        for proven in &report.largest_passing {
            assert!(truth.largest_passing.contains(proven), "budget {budget}");
        }
        for next in &report.next {
            assert!(report.records.iter().all(|r| &r.changes != next));
        }
        assert_eq!(report.next.is_empty(), report.complete);
    }
}

fn str_refs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

#[test]
fn input_order_does_not_change_the_report() {
    let base = retry_base();
    let changes = retry_changes(&base);
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for budget in [0, 3, 5, 8] {
        let reference = serde_json::to_string(&run(&base, &changes, budget).0).unwrap();
        for order in orders {
            let shuffled: Vec<Change> = order.iter().map(|i| changes[*i].clone()).collect();
            let json = serde_json::to_string(&run(&base, &shuffled, budget).0).unwrap();
            assert_eq!(json, reference, "order {order:?} budget {budget}");
        }
    }
}

#[test]
fn json_contract_has_stable_keys() {
    let base = retry_base();
    let (report, _) = run(&base, &retry_changes(&base), 8);
    let value = serde_json::to_value(&report).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = vec![
        "base",
        "budget",
        "changes",
        "check",
        "checks_run",
        "complete",
        "conflicting",
        "conflicts",
        "evaluated",
        "full",
        "largest_passing",
        "minimal_failing",
        "next",
        "notes",
        "possible_largest_passing",
        "possible_minimal_failing",
        "records",
        "total",
        "untested",
        "untested_by_size",
    ];
    expected.sort_unstable();
    let mut keys = keys;
    keys.sort_unstable();
    assert_eq!(keys, expected);

    assert_eq!(value["check"], "deadline");
    assert_eq!(value["changes"], serde_json::json!(["a", "b", "c"]));
    assert_eq!(value["base"], "pass");
    assert_eq!(value["full"], "fail");
    assert_eq!(value["minimal_failing"], serde_json::json!([["a", "b"]]));
    assert_eq!(value["untested"], 0);
    let record = &value["records"][4];
    let mut record_keys: Vec<&str> = record
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    record_keys.sort_unstable();
    assert_eq!(
        record_keys,
        ["changes", "conflicts", "order", "reason", "status"]
    );
    assert_eq!(record["status"], "fail");
    assert_eq!(record["reason"], "9s exceeds 6s");
    assert_eq!(value["records"][0]["reason"], serde_json::Value::Null);

    let (zero, _) = run(&base, &retry_changes(&base), 0);
    let zero = serde_json::to_value(&zero).unwrap();
    assert_eq!(zero["base"], serde_json::Value::Null);
    assert_eq!(zero["full"], serde_json::Value::Null);
    assert_eq!(zero["untested"], 8);
}

#[test]
fn a_fix_makes_failures_nonmonotone() {
    let base = retry_base();
    let mut changes = retry_changes(&base);
    let mut fix = base.fork("d-fix");
    fix.write(LIMIT, "9");
    changes.push(fix.change());

    // With one selection the full set passes and is proven largest, but
    // nothing is claimed about failing subsets.
    let (one, _) = run(&base, &changes, 1);
    assert_eq!(one.full, Some(Status::Pass));
    assert_eq!(one.largest_passing, [sel(&["a", "b", "c", "d-fix"])]);
    assert_eq!(one.minimal_failing.len(), 0);
    assert!(!one.complete);
    assert_eq!(one.untested, Some(15));

    let (all, calls) = run(&base, &changes, 16);
    assert!(all.complete);
    assert_eq!(calls, 16);
    assert_eq!(all.minimal_failing, [sel(&["a", "b"])]);
    assert_eq!(all.largest_passing, [sel(&["a", "b", "c", "d-fix"])]);
    assert_eq!(status_of(&all, &["a", "b", "c"]), Some(Status::Fail));
    assert_eq!(status_of(&all, &["a", "b", "d-fix"]), Some(Status::Pass));
}

#[test]
fn a_broken_base_is_the_minimal_failure() {
    let base = Snapshot::new([(RETRY, "4"), (HTTP, "2")]);
    let mut repair = base.fork("repair");
    repair.write(RETRY, "3");
    let mut docs = base.fork("docs");
    docs.write(DOCS, "notes");
    let changes = [docs.change(), repair.change()];

    let (two, _) = run(&base, &changes, 2);
    assert_eq!(two.base, Some(Status::Fail));
    assert_eq!(two.minimal_failing, [sel(&[])]);
    assert!(two.notes.iter().any(|n| n.contains("base fails")));

    let (all, _) = run(&base, &changes, 4);
    assert!(all.complete);
    assert_eq!(all.minimal_failing, [sel(&[])]);
    assert_eq!(all.largest_passing, [sel(&["docs", "repair"])]);
    assert_eq!(status_of(&all, &["docs"]), Some(Status::Fail));
    assert_eq!(status_of(&all, &["repair"]), Some(Status::Pass));
}

#[test]
fn conflicts_are_reported_and_never_checked() {
    let base = retry_base();
    let mut a = base.fork("a");
    a.write(RETRY, "1");
    let mut b = base.fork("b");
    b.write(RETRY, "3");
    let mut c = base.fork("c");
    c.write(DOCS, "x");
    let changes = [a.change(), b.change(), c.change()];

    let (report, calls) = run(&base, &changes, 8);
    assert!(report.complete);
    assert_eq!(report.full, Some(Status::Conflict));
    assert_eq!(report.evaluated, 7, "{{a, b}} is inferred, not evaluated");
    assert_eq!(report.checks_run, 6);
    assert_eq!(calls, 6);
    assert_eq!(report.conflicting, Some(2));
    assert_eq!(report.untested, Some(0));
    let full = report
        .records
        .iter()
        .find(|r| r.status == Status::Conflict)
        .unwrap();
    assert_eq!(full.changes, sel(&["a", "b", "c"]));
    assert_eq!(full.conflicts.len(), 1);
    assert_eq!(full.conflicts[0].path, RETRY);
    assert_eq!(full.conflicts[0].kind, "edit/edit");
    assert_eq!(full.conflicts[0].sides, sel(&["a", "b"]));
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].groups, [sel(&["a"]), sel(&["b"])]);
    assert_eq!(status_of(&report, &["a", "b"]), None);
    assert_eq!(report.minimal_failing.len(), 0);
    assert_eq!(report.largest_passing, [sel(&["a", "c"]), sel(&["b", "c"])]);
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("conflicts on 1 path"))
    );

    let (one, _) = run(&base, &changes, 1);
    assert_eq!(one.checks_run, 0);
    assert_eq!(one.conflicting, Some(2));
    assert_eq!(one.untested, Some(6));
    assert_eq!(one.largest_passing.len(), 0);
}

#[test]
fn delete_edit_and_identical_edits() {
    let base = retry_base();
    let mut a = base.fork("a");
    a.delete(DOCS).unwrap();
    let mut b = base.fork("b");
    b.write(DOCS, "changed");
    let mut c = base.fork("c");
    c.write(DOCS, "changed");
    let (report, _) = run(&base, &[a.change(), b.change(), c.change()], 8);
    assert!(report.complete);
    assert_eq!(report.conflicts[0].kind, "delete/edit");
    assert_eq!(report.conflicts[0].groups, [sel(&["a"]), sel(&["b", "c"])]);
    assert_eq!(status_of(&report, &["b", "c"]), Some(Status::Pass));
    assert_eq!(report.conflicting, Some(3));
    // Deleting alone also passes, but keeping both writers accepts more changes.
    assert_eq!(report.largest_passing, [sel(&["b", "c"])]);
}

#[test]
fn invalid_selections_are_errors_before_any_check() {
    let base = retry_base();
    let calls = Arc::new(AtomicUsize::new(0));
    let check = deadline(&calls);
    let a = base.fork("a").change();

    let err = diagnose(&base, &[a.clone(), a.clone()], &check, 8).unwrap_err();
    assert_eq!(err, DiagnosisError::DuplicateChange { name: "a".into() });
    assert_eq!(err.to_string(), "change a was given twice");

    let other = Snapshot::new([("x", "y")]);
    let foreign = other.fork("foreign").change();
    let err = diagnose(&base, &[a, foreign], &check, 8).unwrap_err();
    assert_eq!(
        err,
        DiagnosisError::BaseMismatch {
            change: "foreign".into(),
            expected: base.id(),
            found: other.id(),
        }
    );
    assert!(err.to_string().contains("foreign is based on"));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn no_changes_means_only_the_base() {
    let base = retry_base();
    let (report, _) = run(&base, &[], 5);
    assert!(report.complete);
    assert_eq!(report.evaluated, 1);
    assert_eq!(report.total, Some(1));
    assert_eq!(report.base, Some(Status::Pass));
    assert_eq!(report.full, Some(Status::Pass));
    assert_eq!(report.largest_passing, [sel(&[])]);

    let (zero, _) = run(&base, &[], 0);
    assert_eq!(zero.untested, Some(1));
    assert_eq!(zero.next, [sel(&[])]);
}

fn numbered(base: &Snapshot, n: usize) -> Vec<Change> {
    (0..n)
        .map(|i| {
            let name = format!("c{i:05}");
            let mut work = base.fork(&name);
            work.write(&name, "on");
            work.change()
        })
        .collect()
}

fn pair_check(calls: &Arc<AtomicUsize>, left: &'static str, right: &'static str) -> Check {
    let calls = Arc::clone(calls);
    Check::new("pair", move |view| {
        calls.fetch_add(1, Ordering::Relaxed);
        if view.read(left).is_some() && view.read(right).is_some() {
            Err(format!("{left} and {right} interact"))
        } else {
            Ok(())
        }
    })
}

#[test]
fn twelve_changes_with_a_small_budget_find_the_pair() {
    let base = Snapshot::new([("readme", "")]);
    let changes = numbered(&base, 12);
    let calls = Arc::new(AtomicUsize::new(0));
    let check = pair_check(&calls, "c00003", "c00009");
    let report = diagnose(&base, &changes, &check, 16).unwrap();
    assert!(report.evaluated <= 16);
    assert_eq!(calls.load(Ordering::Relaxed), report.checks_run);
    assert_eq!(report.minimal_failing, [sel(&["c00003", "c00009"])]);
    assert_eq!(report.total, Some(4096));
    assert_eq!(report.untested, Some(4096 - report.evaluated as u64));
    assert!(!report.complete);
    assert_eq!(report.next.len(), 5);
    // Whatever is listed as largest passing really is: its only supersets
    // contain both interacting changes.
    for passing in &report.largest_passing {
        assert_eq!(passing.len(), 11);
    }
}

#[test]
fn hundreds_of_changes_stay_bounded() {
    let base = Snapshot::new([("readme", "")]);
    let changes = numbered(&base, 200);
    let calls = Arc::new(AtomicUsize::new(0));
    let check = pair_check(&calls, "c00017", "c00142");
    let report = diagnose(&base, &changes, &check, 60).unwrap();
    assert!(report.evaluated <= 60);
    assert_eq!(report.minimal_failing, [sel(&["c00017", "c00142"])]);
    assert_eq!(report.total, None);
    assert_eq!(report.untested, None);
    assert_eq!(report.untested_by_size, None);
    assert!(!report.complete);
    assert!(report.notes.iter().any(|n| n.contains("too many to count")));

    let calls = Arc::new(AtomicUsize::new(0));
    let check = pair_check(&calls, "c00017", "c00142");
    let many = numbered(&base, 5_000);
    let report = diagnose(&base, &many, &check, 3).unwrap();
    assert_eq!(report.evaluated, 3);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert_eq!(report.next.len(), 5);
}

#[test]
fn sixty_three_and_sixty_four_changes_count_without_overflow() {
    let base = Snapshot::new([("readme", "")]);
    let calls = Arc::new(AtomicUsize::new(0));
    let check = pair_check(&calls, "none", "none");
    let report = diagnose(&base, &numbered(&base, 63), &check, 2).unwrap();
    assert_eq!(report.total, Some(1 << 63));
    assert_eq!(report.untested, Some((1 << 63) - 2));
    let by_size = report.untested_by_size.unwrap();
    assert_eq!(by_size.len(), 64);
    assert_eq!(by_size[0], 0, "the base was tested");
    assert_eq!(by_size[63], 0, "the full selection was tested");
    assert_eq!(by_size[1], 63);

    let report = diagnose(&base, &numbered(&base, 64), &check, 2).unwrap();
    assert_eq!(report.total, None);
    assert_eq!(report.untested, None);
}

#[test]
fn conflict_free_selections_are_counted_for_forty_changes() {
    // Changes 2i and 2i+1 disagree about file i, so each of the 20 pairs
    // offers three conflict-free options: neither, left or right.
    let base = Snapshot::new([("readme", "")]);
    let changes: Vec<Change> = (0..40)
        .map(|i| {
            let name = format!("c{i:02}");
            let mut work = base.fork(&name);
            work.write(format!("file{}", i / 2), &name);
            work.change()
        })
        .collect();
    let calls = Arc::new(AtomicUsize::new(0));
    let check = pair_check(&calls, "none", "none");
    let report = diagnose(&base, &changes, &check, 1).unwrap();
    assert_eq!(report.full, Some(Status::Conflict));
    assert_eq!(report.conflicts.len(), 20);
    let free = 3u64.pow(20);
    assert_eq!(report.untested, Some(free));
    assert_eq!(report.conflicting, Some((1 << 40) - free));
    let counts = report.untested_by_size.unwrap();
    assert_eq!(counts.iter().sum::<u64>(), free);
    assert_eq!(counts[1], 40);
    assert_eq!(counts[20], 1 << 20);
    assert_eq!(counts[21], 0);
}

#[test]
fn one_conflict_among_twenty_changes_with_two_evaluations() {
    let base = Snapshot::new([("path", "original")]);
    let changes = (0..20)
        .map(|i| {
            let mut work = base.fork(format!("c{i}"));
            if i < 2 {
                work.write("path", format!("version {i}"));
            }
            work.change()
        })
        .collect::<Vec<_>>();
    let report = diagnose(&base, &changes, &Check::new("ok", |_| Ok(())), 2).unwrap();
    assert_eq!(report.evaluated, 2);
    assert_eq!(report.checks_run, 1);
    assert_eq!(report.conflicting, Some(1 << 18));
    assert_eq!(report.untested, Some(3 * (1 << 18) - 1));
    let counts = report.untested_by_size.unwrap();
    assert_eq!(counts[0], 0);
    assert_eq!(counts[2], 189);
    assert_eq!(counts[19], 2);
}

const N: usize = 5;

/// A pseudo-random, nonmonotone outcome for every selection of `N`
/// changes. Some seeds add a conflict between changes 0 and 1.
fn truth_table(seed: u64) -> Vec<Status> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    let conflict = seed % 3 == 0;
    (0..1usize << N)
        .map(|mask| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            if conflict && mask & 0b11 == 0b11 {
                Status::Conflict
            } else if (state >> 33) % 3 != 0 {
                Status::Pass
            } else {
                Status::Fail
            }
        })
        .collect()
}

fn mask_names(mask: usize) -> Vec<String> {
    (0..N)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("w{i}"))
        .collect()
}

fn names_mask(names: &[String]) -> usize {
    names
        .iter()
        .map(|n| n[1..].parse::<usize>().unwrap())
        .fold(0, |acc, i| acc | (1 << i))
}

/// Brute-force minimal failing and largest passing selections.
fn brute_force(truth: &[Status]) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    let all = 1usize << N;
    let sorted = |masks: Vec<usize>| {
        let mut list: Vec<Vec<String>> = masks.into_iter().map(mask_names).collect();
        list.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        list
    };
    let minimal = (0..all)
        .filter(|&m| {
            truth[m] == Status::Fail && (0..m).all(|s| s & m != s || truth[s] != Status::Fail)
        })
        .collect();
    let largest = (0..all)
        .filter(|&m| {
            truth[m] == Status::Pass
                && (0..all).all(|s| s.count_ones() <= m.count_ones() || truth[s] != Status::Pass)
        })
        .collect();
    (sorted(minimal), sorted(largest))
}

fn assert_sound(report: &Diagnosis, truth: &[Status], context: &str) {
    let (minimal, largest) = brute_force(truth);
    let recorded: Vec<usize> = report
        .records
        .iter()
        .map(|r| names_mask(&r.changes))
        .collect();
    for record in &report.records {
        assert_eq!(
            record.status,
            truth[names_mask(&record.changes)],
            "{context}"
        );
    }
    for proven in &report.minimal_failing {
        assert!(minimal.contains(proven), "{context}: {proven:?}");
    }
    for proven in &report.largest_passing {
        assert!(largest.contains(proven), "{context}: {proven:?}");
    }
    // A possible result is open: some relevant selection is untested.
    for possible in &report.possible_minimal_failing {
        let m = names_mask(possible);
        assert_eq!(truth[m], Status::Fail, "{context}");
        assert!(
            (0..m).any(|s| s & m == s && !recorded.contains(&s)),
            "{context}: {possible:?}"
        );
    }
    for possible in &report.possible_largest_passing {
        let m = names_mask(possible);
        assert_eq!(truth[m], Status::Pass, "{context}");
        assert!(
            (0usize..1 << N).any(|s| s.count_ones() > m.count_ones()
                && truth[s] != Status::Conflict
                && !recorded.contains(&s)),
            "{context}: {possible:?}"
        );
    }
    if report.complete {
        assert_eq!(report.minimal_failing, minimal, "{context}");
        assert_eq!(report.largest_passing, largest, "{context}");
        assert_eq!(report.possible_minimal_failing.len(), 0, "{context}");
        assert_eq!(report.possible_largest_passing.len(), 0, "{context}");
    }
}

/// Each change creates its own file; a truth table over the present files
/// decides pass or fail, so results are arbitrary and nonmonotone.
#[test]
fn arbitrary_truth_tables_never_produce_false_claims() {
    let base = Snapshot::new([("shared", "base")]);
    for seed in 0..40u64 {
        let truth = Arc::new(truth_table(seed));
        let changes: Vec<Change> = (0..N)
            .map(|i| {
                let mut work = base.fork(format!("w{i}"));
                work.write(format!("f{i}"), "on");
                if truth[0b11] == Status::Conflict && i < 2 {
                    work.write("shared", format!("side {i}"));
                }
                work.change()
            })
            .collect();
        for budget in [0, 1, 2, 3, 5, 8, 13, 21, 32, 40] {
            let table = Arc::clone(&truth);
            let calls = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&calls);
            let check = Check::new("table", move |view| {
                counter.fetch_add(1, Ordering::Relaxed);
                let mask = (0..N)
                    .filter(|i| view.read(&format!("f{i}")).is_some())
                    .fold(0, |acc, i| acc | (1 << i));
                if table[mask] == Status::Pass {
                    Ok(())
                } else {
                    Err(format!("mask {mask:05b}"))
                }
            });
            let report = diagnose(&base, &changes, &check, budget).unwrap();
            let context = format!("seed {seed} budget {budget}");
            assert!(report.evaluated <= budget, "{context}");
            assert_eq!(
                calls.load(Ordering::Relaxed),
                report.checks_run,
                "{context}"
            );
            assert_eq!(report.complete, report.untested == Some(0), "{context}");
            assert_sound(&report, &truth, &context);
            if budget >= 32 {
                assert!(report.complete, "{context}");
            }
        }
    }
}
