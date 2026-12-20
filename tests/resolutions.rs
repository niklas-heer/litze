//! Reusable conflict decisions bound to their exact inputs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use litze::{
    Change, ComposeError, Conflict, ConflictKind, RecordError, Resolution, ResolutionRecord,
    ResolveError, Snapshot, StaleReason, View, compose, compose_with,
};

fn base() -> Snapshot {
    Snapshot::new([("a.txt", "alpha"), ("b.txt", "beta"), ("c.txt", "gamma")])
}

fn conflicts(err: ComposeError) -> Vec<Conflict> {
    match err {
        ComposeError::Conflicts(conflicts) => conflicts,
        other => panic!("expected conflicts, got {other:?}"),
    }
}

fn only_conflict(base: &Snapshot, changes: &[Change]) -> Conflict {
    let mut found = conflicts(compose(base, changes).unwrap_err());
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(i);
        for mut tail in permutations(&rest) {
            tail.insert(0, first.clone());
            out.push(tail);
        }
    }
    out
}

fn edit(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut work = base.fork(name);
    work.write(path, content);
    work.change()
}

#[test]
fn a_decision_resolves_exactly_its_conflict() {
    let base = base();
    let a = edit(&base, "a", "a.txt", "from a");
    let b = edit(&base, "b", "a.txt", "from b");
    let inputs = [a.clone(), b.clone()];
    let conflict = only_conflict(&base, &inputs);
    assert_eq!(conflict.kind, ConflictKind::EditEdit);
    let choice = conflict.choose("b").unwrap();
    assert_eq!(choice.conflict(), conflict.id());
    assert_eq!(choice.chosen(), b.revision_id());
    assert_eq!(choice.side(), "b");
    assert_eq!(choice.base(), base.tree_id());
    assert!(choice.applies_to(&inputs));
    assert!(!choice.applies_to(std::slice::from_ref(&a)));

    let candidate = compose_with(&base, &inputs, std::slice::from_ref(&choice)).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("from b"));
    assert_eq!(candidate.decisions(), [choice.id()]);
    assert_eq!(inputs, [a, b], "inputs survive");
    assert_eq!(base.read_str("a.txt"), Some("alpha"));

    // Choosing the other side gives another candidate identity.
    let other = conflict.choose("a").unwrap();
    assert_ne!(other.id(), choice.id());
    let alternative = compose_with(&base, &inputs, &[other]).unwrap();
    assert_ne!(alternative.id(), candidate.id());
    assert_eq!(alternative.read_str("a.txt"), Some("from a"));

    assert_eq!(
        conflict.choose("nobody"),
        Err(ResolveError::UnknownSide {
            name: "nobody".into()
        })
    );
}

#[test]
fn decisions_survive_unrelated_additions_and_order() {
    let base = base();
    let a = edit(&base, "a", "a.txt", "from a");
    let b = edit(&base, "b", "a.txt", "from b");
    let choice = only_conflict(&base, &[a.clone(), b.clone()])
        .choose("a")
        .unwrap();
    let c = edit(&base, "c", "c.txt", "unrelated");
    let d = edit(&base, "d", "new.txt", "unrelated too");

    let reference = compose_with(
        &base,
        &[a.clone(), b.clone(), c.clone(), d.clone()],
        std::slice::from_ref(&choice),
    )
    .unwrap();
    assert_eq!(reference.read_str("a.txt"), Some("from a"));
    assert_eq!(reference.read_str("c.txt"), Some("unrelated"));
    let snapshot = reference.materialize();
    for order in permutations(&[a.clone(), b.clone(), c.clone(), d]) {
        let candidate = compose_with(&base, &order, std::slice::from_ref(&choice)).unwrap();
        assert_eq!(candidate.id(), reference.id());
        assert_eq!(candidate.materialize(), snapshot);
    }
    let smaller = compose_with(&base, &[a, b, c], &[choice]).unwrap();
    assert_ne!(smaller.id(), reference.id(), "the candidate still changes");
}

#[test]
fn decisions_expire_when_a_participant_changes() {
    let base = base();
    let a = edit(&base, "a", "a.txt", "from a");
    let mut work_b = base.fork("b");
    work_b.write("a.txt", "from b");
    let b = work_b.change();
    let choice = only_conflict(&base, &[a.clone(), b]).choose("a").unwrap();

    // An unrelated edit in a participant is still a new revision.
    work_b.write("b.txt", "also changed");
    let b2 = work_b.change();
    let err = compose_with(
        &base,
        &[a.clone(), b2.clone()],
        std::slice::from_ref(&choice),
    )
    .unwrap_err();
    let fresh = conflicts(err);
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh[0].id(), choice.conflict());
    assert!(!choice.applies_to(&[a.clone(), b2.clone()]));

    // Once the conflict is gone, the old decision is reported as stale
    // instead of being ignored.
    work_b.revert("a.txt");
    let b3 = work_b.change();
    match compose_with(&base, &[a.clone(), b3], std::slice::from_ref(&choice)).unwrap_err() {
        ComposeError::StaleResolutions(stale) => {
            assert_eq!(stale.len(), 1);
            assert_eq!(stale[0].decision, choice.id());
            assert_eq!(stale[0].reason, StaleReason::NoSuchConflict);
        }
        other => panic!("expected stale decisions, got {other:?}"),
    }

    // A participant that is not selected leaves the decision unused too.
    let c = edit(&base, "c", "c.txt", "x");
    assert!(matches!(
        compose_with(&base, &[a, c], &[choice]),
        Err(ComposeError::StaleResolutions(_))
    ));
}

#[test]
fn decisions_from_another_base_are_stale() {
    let base = base();
    let choice = only_conflict(
        &base,
        &[
            edit(&base, "a", "a.txt", "1"),
            edit(&base, "b", "a.txt", "2"),
        ],
    )
    .choose("a")
    .unwrap();
    let other = Snapshot::new([("a.txt", "other")]);
    let changes = [
        edit(&other, "a", "a.txt", "1"),
        edit(&other, "b", "a.txt", "2"),
    ];
    // The same names and edits on another base are another conflict.
    assert!(matches!(
        compose_with(&other, &changes, std::slice::from_ref(&choice)),
        Err(ComposeError::Conflicts(_))
    ));
    let alone = [edit(&other, "a", "a.txt", "1")];
    match compose_with(&other, &alone, &[choice]).unwrap_err() {
        ComposeError::StaleResolutions(stale) => {
            assert_eq!(stale[0].reason, StaleReason::OtherBase);
        }
        other => panic!("expected stale decisions, got {other:?}"),
    }
}

#[test]
fn contradictory_decisions_are_rejected() {
    let base = base();
    let changes = [
        edit(&base, "a", "a.txt", "1"),
        edit(&base, "b", "a.txt", "2"),
    ];
    let conflict = only_conflict(&base, &changes);
    let (first, second) = (conflict.choose("a").unwrap(), conflict.choose("b").unwrap());
    assert_eq!(
        compose_with(&base, &changes, &[first.clone(), second]).unwrap_err(),
        ComposeError::DuplicateResolution {
            conflict: conflict.id()
        }
    );
    // Repeating the same decision is harmless.
    let candidate = compose_with(&base, &changes, &[first.clone(), first]).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("1"));
}

#[test]
fn unresolved_conflicts_keep_every_side_while_others_resolve() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "a1");
    a.write("b.txt", "a2");
    let mut b = base.fork("b");
    b.write("a.txt", "b1");
    b.write("b.txt", "b2");
    let changes = [a.change(), b.change()];
    let found = conflicts(compose(&base, &changes).unwrap_err());
    assert_eq!(found.len(), 2);
    let decide_a = found[0].choose("a").unwrap();
    let remaining =
        conflicts(compose_with(&base, &changes, std::slice::from_ref(&decide_a)).unwrap_err());
    assert_eq!(
        remaining,
        [found[1].clone()],
        "untouched conflict is intact"
    );
    let decide_b = remaining[0].choose("b").unwrap();
    let candidate = compose_with(&base, &changes, &[decide_b, decide_a]).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("a1"));
    assert_eq!(candidate.read_str("b.txt"), Some("b2"));
}

#[test]
fn rename_and_delete_decisions() {
    let base = base();
    let mut left = base.fork("left");
    left.rename("a.txt", "left.txt").unwrap();
    let mut right = base.fork("right");
    right.rename("a.txt", "right.txt").unwrap();
    let mut editor = base.fork("editor");
    editor.write("a.txt", "edited");
    let changes = [left.change(), right.change(), editor.change()];
    let conflict = only_conflict(&base, &changes);
    assert_eq!(conflict.kind, ConflictKind::RenameRename);
    let candidate = compose_with(&base, &changes, &[conflict.choose("right").unwrap()]).unwrap();
    assert_eq!(
        candidate.read_str("right.txt"),
        Some("edited"),
        "edit follows"
    );
    assert_eq!(candidate.read("left.txt"), None);
    assert_eq!(candidate.read("a.txt"), None);
    assert_eq!(
        candidate.materialize().file_id("right.txt"),
        base.file_id("a.txt")
    );

    let mut deleter = base.fork("deleter");
    deleter.delete("a.txt").unwrap();
    let changes = [deleter.change(), editor.change()];
    let conflict = only_conflict(&base, &changes);
    assert_eq!(conflict.kind, ConflictKind::DeleteEdit);
    let removal = compose_with(&base, &changes, &[conflict.choose("deleter").unwrap()]).unwrap();
    assert_eq!(removal.read("a.txt"), None);
    let kept = compose_with(&base, &changes, &[conflict.choose("editor").unwrap()]).unwrap();
    assert_eq!(kept.read_str("a.txt"), Some("edited"));
}

#[test]
fn collision_winner_moves_and_loser_is_kept_or_dropped_explicitly() {
    let base = base();
    let mut mover = base.fork("mover");
    mover.rename("a.txt", "x.txt").unwrap();
    let mut creator = base.fork("creator");
    creator.write("x.txt", "created");
    let mut editor = base.fork("editor");
    editor.write("a.txt", "edited");
    let changes = [mover.change(), creator.change(), editor.change()];
    let conflict = only_conflict(&base, &changes);

    assert_eq!(conflict.kind, ConflictKind::Collision);
    assert_eq!(conflict.path, "x.txt");
    let names: Vec<&str> = conflict.sides.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["creator", "editor", "mover"]);

    let winner = compose_with(&base, &changes, &[conflict.choose("mover").unwrap()]).unwrap();
    assert_eq!(winner.read_str("x.txt"), Some("edited"));
    assert_eq!(winner.read("a.txt"), None);
    // The editor shaped the same file, so choosing it places that file too.
    let via_editor = compose_with(&base, &changes, &[conflict.choose("editor").unwrap()]).unwrap();
    assert_eq!(via_editor.materialize(), winner.materialize());

    let created = compose_with(&base, &changes, &[conflict.choose("creator").unwrap()]).unwrap();
    assert_eq!(created.read_str("x.txt"), Some("created"));
    assert_eq!(
        created.read_str("a.txt"),
        Some("edited"),
        "the losing file stays at its base path with its edit"
    );
    assert_eq!(
        created.materialize().file_id("a.txt"),
        base.file_id("a.txt")
    );
}

#[test]
fn resolved_compositions_are_deterministic_in_every_order() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "a");
    a.rename("b.txt", "a-b.txt").unwrap();
    let mut b = base.fork("b");
    b.write("a.txt", "b");
    b.rename("b.txt", "b-b.txt").unwrap();
    let mut c = base.fork("c");
    c.write("c.txt", "c");
    c.write("b.txt", "edited b");
    let changes = [a.change(), b.change(), c.change()];
    let found = conflicts(compose(&base, &changes).unwrap_err());
    let kinds: Vec<ConflictKind> = found.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ConflictKind::EditEdit, ConflictKind::RenameRename]);
    let decisions = [found[0].choose("b").unwrap(), found[1].choose("a").unwrap()];

    let reference = compose_with(&base, &changes, &decisions).unwrap();
    assert_eq!(reference.read_str("a.txt"), Some("b"));
    assert_eq!(reference.read_str("a-b.txt"), Some("edited b"));
    let snapshot = reference.materialize();
    let reversed = [decisions[1].clone(), decisions[0].clone()];
    for order in permutations(&changes) {
        for set in [&decisions, &reversed] {
            assert_eq!(conflicts(compose(&base, &order).unwrap_err()), found);
            let candidate = compose_with(&base, &order, set).unwrap();
            assert_eq!(candidate.id(), reference.id());
            assert_eq!(candidate.materialize(), snapshot);
        }
    }
}

#[test]
fn decision_records_round_trip_and_reject_tampering() {
    let base = base();
    let changes = [
        edit(&base, "a", "a.txt", "1"),
        edit(&base, "b", "a.txt", "2"),
    ];
    let choice = only_conflict(&base, &changes).choose("b").unwrap();
    let json = serde_json::to_string(&choice.to_record()).unwrap();
    let record: ResolutionRecord = serde_json::from_str(&json).unwrap();
    let restored = Resolution::from_record(&record).unwrap();
    assert_eq!(restored, choice);
    let candidate = compose_with(&base, &changes, &[restored]).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("2"));

    let mut bad = record.clone();
    bad.chosen = changes[0].revision_id();
    assert!(matches!(
        Resolution::from_record(&bad),
        Err(RecordError::InvalidDecision { .. })
    ));
    let mut bad = record.clone();
    bad.side = "a".into();
    assert!(Resolution::from_record(&bad).is_err());
    let mut bad = record.clone();
    bad.participants = vec![bad.chosen];
    assert!(Resolution::from_record(&bad).is_err());
    let mut bad = record;
    bad.participants.reverse();
    assert!(matches!(
        Resolution::from_record(&bad),
        Err(RecordError::InvalidDecision { .. })
    ));
}

#[test]
fn one_contributor_can_supply_both_files_after_a_move_loses() {
    let base = Snapshot::new([("b", "beta"), ("c", "gamma"), ("d", "delta")]);
    let mut left = base.fork("c2");
    left.rename("c", "x").unwrap();
    let mut right = base.fork("c3");
    right.rename("b", "x").unwrap();
    right.rename("d", "b").unwrap();
    let changes = [left.change(), right.change()];
    let first = only_conflict(&base, &changes).choose("c2").unwrap();
    let second =
        conflicts(compose_with(&base, &changes, std::slice::from_ref(&first)).unwrap_err())
            .remove(0);
    assert_eq!(second.path, "b");
    assert!(matches!(
        second.choose("c3"),
        Err(ResolveError::Ambiguous { .. })
    ));
    assert!(
        second
            .choose_file("c3", base.file_id("c").unwrap())
            .is_err()
    );
    for path in ["b", "d"] {
        let file = base.file_id(path).unwrap();
        let decision = second.choose_file("c3", file).unwrap();
        let replay = Resolution::from_record(&decision.to_record()).unwrap();
        let merged = compose_with(&base, &changes, &[replay, first.clone()])
            .unwrap()
            .materialize();
        assert_eq!(merged.file_id("b"), Some(file));
        assert_eq!(merged.read("b"), base.read(path));
        assert_eq!(merged.file_id("x"), base.file_id("c"));
        assert_eq!(merged.read_str("d"), (path == "b").then_some("delta"));
    }
}
