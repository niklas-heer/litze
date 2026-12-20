//! Library behavior tests for composing workspace changes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use litze::{
    Check, ComposeError, ConflictKind, Edit, Snapshot, View, WorkspaceError, compose, verify,
};

fn base() -> Snapshot {
    Snapshot::new([("a.txt", "alpha"), ("b.txt", "beta"), ("c.txt", "gamma")])
}

fn conflicts(err: ComposeError) -> Vec<litze::Conflict> {
    match err {
        ComposeError::Conflicts(conflicts) => conflicts,
        other => panic!("expected conflicts, got {other:?}"),
    }
}

#[test]
fn fork_shares_the_base_and_keeps_edits_private() {
    let base = base();
    let mut ws = base.fork("w");
    assert!(ws.base().shares_storage_with(&base));

    ws.write("a.txt", "changed");
    ws.write("new.txt", "fresh");
    ws.delete("c.txt").unwrap();

    assert_eq!(ws.read_str("a.txt"), Some("changed"));
    assert_eq!(ws.read_str("c.txt"), None);
    assert_eq!(ws.paths(), ["a.txt", "b.txt", "new.txt"]);
    assert_eq!(ws.edits().count(), 3, "only edits are stored");

    assert_eq!(base.read_str("a.txt"), Some("alpha"));
    assert_eq!(base.paths(), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(base.id(), self::base().id());
}

#[test]
fn writing_base_content_back_and_reverting_drop_edits() {
    let base = base();
    let mut ws = base.fork("w");
    ws.write("a.txt", "x");
    ws.write("a.txt", "alpha");
    assert!(ws.change().is_empty());

    ws.write("b.txt", "x");
    ws.revert("b.txt");
    assert!(ws.change().is_empty());

    ws.write("only-mine.txt", "x");
    ws.delete("only-mine.txt").unwrap();
    assert!(
        ws.change().is_empty(),
        "deleting a private add leaves no edit"
    );
}

#[test]
fn deleting_a_missing_path_is_an_error() {
    let mut ws = base().fork("w");
    assert_eq!(
        ws.delete("nope"),
        Err(WorkspaceError::Missing {
            path: "nope".into()
        })
    );
    ws.delete("a.txt").unwrap();
    assert!(ws.delete("a.txt").is_err(), "already deleted");
}

#[test]
fn disjoint_changes_compose_without_touching_the_base() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "A");
    let mut b = base.fork("b");
    b.delete("b.txt").unwrap();
    b.write("d.txt", "delta");

    let candidate = compose(&base, &[a.change(), b.change()]).unwrap();
    assert!(candidate.base().shares_storage_with(&base));
    assert_eq!(candidate.changes().collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(candidate.read_str("a.txt"), Some("A"));
    assert_eq!(candidate.read("b.txt"), None);
    assert_eq!(candidate.paths(), ["a.txt", "c.txt", "d.txt"]);
    assert_eq!(base.read_str("b.txt"), Some("beta"));

    let accepted = candidate.materialize();
    assert_ne!(accepted.id(), base.id());
    assert_eq!(accepted.paths(), candidate.paths());
    assert_eq!(
        accepted.id(),
        Snapshot::new([("a.txt", "A"), ("c.txt", "gamma"), ("d.txt", "delta")]).id()
    );
}

#[test]
fn composition_is_order_independent_for_disjoint_changes() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "A");
    let mut b = base.fork("b");
    b.write("b.txt", "B");

    let ab = compose(&base, &[a.change(), b.change()])
        .unwrap()
        .materialize();
    let ba = compose(&base, &[b.change(), a.change()])
        .unwrap()
        .materialize();
    assert_eq!(ab.id(), ba.id());
}

#[test]
fn identical_edits_converge() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "same");
    a.delete("c.txt").unwrap();
    let mut b = base.fork("b");
    b.write("a.txt", "same");
    b.delete("c.txt").unwrap();

    let candidate = compose(&base, &[a.change(), b.change()]).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("same"));
    assert_eq!(candidate.read("c.txt"), None);
}

#[test]
fn every_disagreement_is_reported_with_no_winner() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "from a");
    a.write("new.txt", "a's file");
    a.delete("c.txt").unwrap();
    let mut b = base.fork("b");
    b.write("a.txt", "from b");
    b.write("new.txt", "b's file");
    b.write("c.txt", "edited");
    b.write("b.txt", "fine");

    let found = conflicts(compose(&base, &[a.change(), b.change()]).unwrap_err());
    let summary: Vec<(&str, ConflictKind)> =
        found.iter().map(|c| (c.path.as_str(), c.kind)).collect();
    assert_eq!(
        summary,
        [
            ("a.txt", ConflictKind::EditEdit),
            ("c.txt", ConflictKind::DeleteEdit),
            ("new.txt", ConflictKind::AddAdd),
        ]
    );

    let delete_edit = &found[1];
    assert_eq!(delete_edit.sides[0], ("a".into(), Edit::Delete));
    assert_eq!(delete_edit.sides[1].0, "b");
    assert_eq!(
        delete_edit.to_string(),
        "delete/edit conflict on c.txt between a, b"
    );
}

#[test]
fn conflict_results_are_deterministic() {
    let base = base();
    let changes: Vec<_> = ["x", "y", "z"]
        .into_iter()
        .map(|name| {
            let mut ws = base.fork(name);
            ws.write("a.txt", name);
            ws.write("b.txt", name);
            ws.change()
        })
        .collect();
    let first = compose(&base, &changes).unwrap_err();
    for _ in 0..10 {
        assert_eq!(compose(&base, &changes).unwrap_err(), first);
    }
    let found = conflicts(first);
    assert_eq!(found.len(), 2);
    let names: Vec<&str> = found[0].sides.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["x", "y", "z"], "sort sides by change name");
}

#[test]
fn three_way_delete_and_edit_is_one_delete_edit_conflict() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "1");
    let mut b = base.fork("b");
    b.write("a.txt", "2");
    let mut c = base.fork("c");
    c.delete("a.txt").unwrap();
    let found = conflicts(compose(&base, &[a.change(), b.change(), c.change()]).unwrap_err());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, ConflictKind::DeleteEdit);
}

#[test]
fn compose_rejects_invalid_selections() {
    let base = base();
    assert_eq!(compose(&base, &[]).unwrap_err(), ComposeError::Empty);

    let a = base.fork("a").change();
    assert_eq!(
        compose(&base, &[a.clone(), a.clone()]).unwrap_err(),
        ComposeError::DuplicateChange { name: "a".into() }
    );

    let other = Snapshot::new([("a.txt", "other")]);
    let foreign = other.fork("foreign").change();
    assert_eq!(
        compose(&base, &[a, foreign]).unwrap_err(),
        ComposeError::BaseMismatch {
            change: "foreign".into(),
            expected: base.id(),
            found: other.id(),
        }
    );
}

#[test]
fn snapshot_ids_depend_only_on_content() {
    let a = Snapshot::new([("x", "1"), ("y", "2")]);
    let b = Snapshot::new([("y", "2"), ("x", "1")]);
    assert_eq!(a.id(), b.id());
    assert_ne!(a.id(), Snapshot::new([("x", "1"), ("y", "3")]).id());
    assert_ne!(
        Snapshot::new([("ab", "c")]).id(),
        Snapshot::new([("a", "bc")]).id(),
        "fields are length-prefixed"
    );
    assert_eq!(a.id().to_string().len(), 16);
}

#[test]
fn changes_can_pass_alone_and_fail_together() {
    let base = Snapshot::new([("attempts", "2"), ("timeout", "2")]);
    let deadline = Check::new("deadline", |view: &dyn View| {
        let n = |p| view.read_str(p).unwrap().parse::<u32>().unwrap();
        let total = n("attempts") * n("timeout");
        if total <= 6 {
            Ok(())
        } else {
            Err(format!("{total}s > 6s"))
        }
    });
    let mut a = base.fork("a");
    a.write("attempts", "3");
    let mut b = base.fork("b");
    b.write("timeout", "3");

    assert!(verify(&a, &[&deadline]).passed());
    assert!(verify(&b, &[&deadline]).passed());
    let candidate = compose(&base, &[a.change(), b.change()]).unwrap();
    let verdict = verify(&candidate, &[&deadline]);
    assert!(!verdict.passed());
    let failures: Vec<_> = verdict.failures().collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].check, "deadline");
    assert_eq!(failures[0].result, Err("9s > 6s".into()));
}

#[test]
fn verify_runs_every_check() {
    let pass = Check::new("pass", |_: &dyn View| Ok(()));
    let fail = Check::new("fail", |_: &dyn View| Err("no".into()));
    let verdict = verify(&base(), &[&fail, &pass]);
    let names: Vec<&str> = verdict.outcomes.iter().map(|o| o.check.as_str()).collect();
    assert_eq!(names, ["fail", "pass"]);
    assert!(!verdict.passed());
}

#[test]
fn conflicts_do_not_depend_on_selection_order_and_inputs_survive() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "from a");
    a.delete("c.txt").unwrap();
    let mut b = base.fork("b");
    b.write("a.txt", "from b");
    b.write("c.txt", "edited");
    let (a, b) = (a.change(), b.change());
    let (a_before, b_before) = (a.clone(), b.clone());

    let kinds = |err: ComposeError| -> Vec<(String, ConflictKind)> {
        conflicts(err)
            .into_iter()
            .map(|c| (c.path, c.kind))
            .collect()
    };
    let ab = kinds(compose(&base, &[a.clone(), b.clone()]).unwrap_err());
    let ba = kinds(compose(&base, &[b.clone(), a.clone()]).unwrap_err());
    assert_eq!(ab, ba);

    assert_eq!(a, a_before, "a failed compose leaves changes intact");
    assert_eq!(b, b_before);
    assert_eq!(base.read_str("a.txt"), Some("alpha"));
    assert_eq!(base.id(), self::base().id());

    // The same inputs still compose once the conflicting side is dropped.
    let alone = compose(&base, &[a]).unwrap();
    assert_eq!(alone.read_str("a.txt"), Some("from a"));
}

#[test]
fn six_agents_agree_in_every_delivery_order() {
    fn permutations<T>(items: &mut [T], start: usize, visit: &mut impl FnMut(&[T])) {
        if start == items.len() {
            visit(items);
        }
        for i in start..items.len() {
            items.swap(i, start);
            permutations(items, start + 1, visit);
            items.swap(i, start);
        }
    }

    let base = base();
    for overlap in [false, true] {
        let mut changes = (0..6)
            .map(|id| {
                let name = format!("worker-{id}");
                let mut work = base.fork(&name);
                work.write(if overlap { "a.txt" } else { &name }, &name);
                work.change()
            })
            .collect::<Vec<_>>();
        let mut count = 0;
        let reference = compose(&base, &changes);
        assert_eq!(reference.is_err(), overlap);
        permutations(&mut changes, 0, &mut |order| {
            let actual = compose(&base, order);
            match (&reference, actual) {
                (Ok(first), Ok(next)) => {
                    assert_eq!(first.materialize(), next.materialize());
                    assert!(first.changes().eq(next.changes()));
                }
                (Err(ComposeError::Conflicts(first)), Err(ComposeError::Conflicts(next))) => {
                    assert_eq!(first, &next);
                    assert_eq!(next[0].sides.len(), 6);
                }
                _ => panic!("inconsistent composition"),
            }
            count += 1;
        });
        assert_eq!(count, 720);
    }
}

#[test]
fn acceptance_uses_only_the_candidate_that_ran_the_checks() {
    let source = base();
    let mut work = source.fork("same-name");
    work.write("a.txt", "safe");
    let first = compose(&source, &[work.change()]).unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    let rule = Check::new("safe", move |view| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if view.read_str("a.txt") == Some("safe") {
            Ok(())
        } else {
            Err("unsafe value".into())
        }
    });
    let checked = first.check(&[&rule]);
    assert!(checked.verdict().passed());
    work.write("a.txt", "changed");
    let second = compose(&source, &[work.change()]).unwrap();
    assert_eq!(checked.accept().unwrap(), first.materialize());
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(second.check(&[&rule]).accept().is_none());
    assert!(second.check(&[]).accept().is_none());
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
}
