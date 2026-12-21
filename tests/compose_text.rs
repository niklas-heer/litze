//! Behavior of `compose_text`: ordinary edit-edit conflicts combine through
//! `text::combine`, and every other disagreement stays a conflict.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use litze::{
    CandidateId, Change, ComposeError, Conflict, ConflictKind, Snapshot, View, compose,
    compose_text, compose_with, replay_text,
};

const LINES: &str = "one\ntwo\nthree\nfour\nfive\n";

fn base() -> Snapshot {
    Snapshot::new([("f.txt", LINES), ("other.txt", "other\n")])
}

/// `LINES` with line `index` (from 0) replaced.
fn with_line(index: usize, text: &str) -> String {
    LINES
        .lines()
        .enumerate()
        .map(|(at, line)| if at == index { text } else { line })
        .fold(String::new(), |out, line| out + line + "\n")
}

fn edit(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut ws = base.fork(name);
    ws.write(path, content);
    ws.change()
}

fn conflicts(err: ComposeError) -> Vec<Conflict> {
    match err {
        ComposeError::Conflicts(conflicts) => conflicts,
        other => panic!("expected conflicts, got {other:?}"),
    }
}

fn permutations(items: &[Change]) -> Vec<Vec<Change>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let mut rest = items.to_vec();
        rest.remove(index);
        for mut tail in permutations(&rest) {
            tail.insert(0, item.clone());
            out.push(tail);
        }
    }
    out
}

#[test]
fn non_overlapping_edits_combine_in_every_order() {
    let base = base();
    let changes = [
        edit(&base, "a", "f.txt", &with_line(0, "ONE")),
        edit(&base, "b", "f.txt", &with_line(2, "THREE")),
        edit(&base, "c", "f.txt", &with_line(4, "FIVE")),
    ];
    let plain = compose(&base, &changes).unwrap_err();
    assert_eq!(conflicts(plain)[0].kind, ConflictKind::EditEdit);

    let reference = compose_text(&base, &changes).unwrap();
    assert_eq!(
        reference.read_str("f.txt"),
        Some("ONE\ntwo\nTHREE\nfour\nFIVE\n")
    );
    assert_eq!(reference.read_str("other.txt"), Some("other\n"));
    assert!(reference.decisions().is_empty(), "no fabricated decisions");
    let revisions: Vec<_> = reference
        .revisions()
        .map(|(name, id)| (name.to_string(), id))
        .collect();
    let mut expected: Vec<_> = changes
        .iter()
        .map(|change| (change.name().to_string(), change.revision_id()))
        .collect();
    expected.sort();
    assert_eq!(revisions, expected, "the selected revisions, nothing more");

    for order in permutations(&changes) {
        let candidate = compose_text(&base, &order).unwrap();
        assert_eq!(candidate.id(), reference.id());
        assert_eq!(
            candidate.edits().collect::<Vec<_>>(),
            reference.edits().collect::<Vec<_>>()
        );
        assert_eq!(candidate.materialize(), reference.materialize());
    }

    // Rebuilt from scratch in another order: same identity.
    let rebuilt = [
        edit(&base, "c", "f.txt", &with_line(4, "FIVE")),
        edit(&base, "a", "f.txt", &with_line(0, "ONE")),
        edit(&base, "b", "f.txt", &with_line(2, "THREE")),
    ];
    assert_eq!(compose_text(&base, &rebuilt).unwrap().id(), reference.id());
}

#[test]
fn combined_identity_differs_from_every_plain_identity() {
    let base = base();
    let a = edit(&base, "a", "f.txt", &with_line(0, "ONE"));
    let b = edit(&base, "b", "f.txt", &with_line(4, "FIVE"));
    let combined = compose_text(&base, &[a.clone(), b.clone()]).unwrap();

    let conflict = conflicts(compose(&base, &[a.clone(), b.clone()]).unwrap_err()).remove(0);
    for side in ["a", "b"] {
        let chosen = compose_with(
            &base,
            &[a.clone(), b.clone()],
            &[conflict.choose(side).unwrap()],
        )
        .unwrap();
        assert_ne!(chosen.id(), combined.id());
    }
    // Same contents as a single change that made both edits, but a different
    // candidate: the revisions differ.
    let both = edit(&base, "a", "f.txt", "ONE\ntwo\nthree\nfour\nFIVE\n");
    let single = compose(&base, &[both]).unwrap();
    assert_eq!(single.materialize(), combined.materialize());
    assert_ne!(single.id(), combined.id());
}

#[test]
fn clean_compositions_keep_the_plain_identity() {
    let base = base();
    let disjoint = [
        edit(&base, "a", "f.txt", &with_line(0, "ONE")),
        edit(&base, "b", "other.txt", "changed\n"),
    ];
    let identical = [
        edit(&base, "a", "f.txt", &with_line(0, "ONE")),
        edit(&base, "b", "f.txt", &with_line(0, "ONE")),
    ];
    for changes in [&disjoint[..], &identical[..], &disjoint[..1]] {
        let plain = compose(&base, changes).unwrap();
        let text = compose_text(&base, changes).unwrap();
        assert_eq!(text.id(), plain.id());
        assert_eq!(
            text.edits().collect::<Vec<_>>(),
            plain.edits().collect::<Vec<_>>()
        );
    }
}

#[test]
fn overlapping_edits_report_the_plain_conflict() {
    let base = base();
    let changes = [
        edit(&base, "a", "f.txt", &with_line(2, "THREE")),
        edit(&base, "b", "f.txt", &with_line(2, "drei")),
    ];
    assert_eq!(
        compose_text(&base, &changes).unwrap_err(),
        compose(&base, &changes).unwrap_err()
    );
}

#[test]
fn binary_contents_report_the_plain_conflict() {
    let base = Snapshot::new([("bin", &[0_u8, 0xff, 1, 0xfe, 2, 0xfd][..])]);
    let mut a = base.fork("a");
    a.write("bin", [9_u8, 0xff, 1, 0xfe, 2, 0xfd]);
    let mut b = base.fork("b");
    b.write("bin", [0_u8, 0xff, 1, 0xfe, 2, 9]);
    let changes = [a.change(), b.change()];
    let err = compose_text(&base, &changes).unwrap_err();
    assert_eq!(err, compose(&base, &changes).unwrap_err());
    assert_eq!(conflicts(err)[0].kind, ConflictKind::EditEdit);
}

#[test]
fn only_combinable_files_leave_the_conflict_list() {
    let base = Snapshot::new([("f.txt", LINES), ("g.txt", LINES)]);
    let mut a = base.fork("a");
    a.write("f.txt", with_line(0, "ONE"));
    a.write("g.txt", with_line(1, "TWO"));
    let mut b = base.fork("b");
    b.write("f.txt", with_line(4, "FIVE"));
    b.write("g.txt", with_line(1, "zwei"));
    let changes = [a.change(), b.change()];

    let plain = conflicts(compose(&base, &changes).unwrap_err());
    assert_eq!(plain.len(), 2);
    let text = conflicts(compose_text(&base, &changes).unwrap_err());
    let expected: Vec<_> = plain.into_iter().filter(|c| c.path == "g.txt").collect();
    assert_eq!(text, expected);
}

#[test]
fn a_rename_and_edits_combine_and_keep_the_file_identity() {
    let base = base();
    let file = base.file_id("f.txt").unwrap();
    let mut a = base.fork("a");
    a.rename("f.txt", "moved.txt").unwrap();
    a.write("moved.txt", with_line(0, "ONE"));
    let b = edit(&base, "b", "f.txt", &with_line(4, "FIVE"));
    let mut c = base.fork("c");
    c.write("f.txt", with_line(2, "THREE"));

    let changes = [a.change(), b, c.change()];
    let reference = compose_text(&base, &changes).unwrap();
    let tree = reference.materialize();
    assert_eq!(tree.read_str("f.txt"), None);
    assert_eq!(
        tree.read_str("moved.txt"),
        Some("ONE\ntwo\nTHREE\nfour\nFIVE\n")
    );
    assert_eq!(tree.file_id("moved.txt"), Some(file));
    for order in permutations(&changes) {
        assert_eq!(compose_text(&base, &order).unwrap().id(), reference.id());
    }

    // A pure rename on one side combines with edits on the others.
    let mut only_move = base.fork("a");
    only_move.rename("f.txt", "moved.txt").unwrap();
    let changes = [
        only_move.change(),
        edit(&base, "b", "f.txt", &with_line(0, "ONE")),
        edit(&base, "c", "f.txt", &with_line(4, "FIVE")),
    ];
    let tree = compose_text(&base, &changes).unwrap().materialize();
    assert_eq!(
        tree.read_str("moved.txt"),
        Some("ONE\ntwo\nthree\nfour\nFIVE\n")
    );
    assert_eq!(tree.file_id("moved.txt"), Some(file));
}

#[test]
fn path_disputes_deletes_and_additions_stay_conflicts() {
    let base = base();

    let mut to_g = base.fork("a");
    to_g.rename("f.txt", "g.txt").unwrap();
    to_g.write("g.txt", with_line(0, "ONE"));
    let mut to_h = base.fork("b");
    to_h.rename("f.txt", "h.txt").unwrap();
    to_h.write("h.txt", with_line(4, "FIVE"));
    let rename_rename = [to_g.change(), to_h.change()];

    let mut delete = base.fork("a");
    delete.delete("f.txt").unwrap();
    let delete_edit = [
        delete.change(),
        edit(&base, "b", "f.txt", &with_line(4, "FIVE")),
    ];

    let add_add = [
        edit(&base, "a", "new.txt", "x\ny\nz\n"),
        edit(&base, "b", "new.txt", "x\ny\nZ\n"),
    ];

    for (changes, kind) in [
        (&rename_rename, ConflictKind::RenameRename),
        (&delete_edit, ConflictKind::DeleteEdit),
        (&add_add, ConflictKind::AddAdd),
    ] {
        let err = compose_text(&base, changes).unwrap_err();
        assert_eq!(err, compose(&base, changes).unwrap_err());
        assert_eq!(conflicts(err)[0].kind, kind);
    }
}

#[test]
fn a_combined_file_still_collides_at_its_final_path() {
    let base = base();
    let mut a = base.fork("a");
    a.rename("f.txt", "g.txt").unwrap();
    a.write("g.txt", with_line(0, "ONE"));
    let b = edit(&base, "b", "f.txt", &with_line(4, "FIVE"));
    let c = edit(&base, "c", "g.txt", "created\n");
    let changes = [a.change(), b, c];

    // Plain composition stops at the edit conflict; combining it must not
    // hide the path that the combined file now competes for.
    let plain = conflicts(compose(&base, &changes).unwrap_err());
    assert_eq!(plain.len(), 1);
    assert_eq!(plain[0].kind, ConflictKind::EditEdit);

    for order in permutations(&changes) {
        let text = conflicts(compose_text(&base, &order).unwrap_err());
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].kind, ConflictKind::Collision);
        assert_eq!(text[0].path, "g.txt");
    }
}

#[test]
fn replay_rebuilds_a_combined_candidate_from_saved_bytes() {
    let base = base();
    let mut a = base.fork("a");
    a.rename("f.txt", "moved.txt").unwrap();
    a.write("moved.txt", with_line(0, "ONE"));
    let b = edit(&base, "b", "f.txt", &with_line(4, "FIVE"));
    let changes = [a.change(), b];
    let reference = compose_text(&base, &changes).unwrap();
    let saved = reference.materialize().read("moved.txt").unwrap().to_vec();

    for order in permutations(&changes) {
        let mut asked = Vec::new();
        let replayed = replay_text(&base, &order, reference.id(), |path| {
            asked.push(path.to_string());
            Some(saved.clone())
        })
        .unwrap();
        assert_eq!(asked, ["moved.txt"]);
        assert_eq!(replayed.id(), reference.id());
        assert_eq!(replayed.materialize(), reference.materialize());
        assert_eq!(replayed.decisions(), reference.decisions());
    }
}

#[test]
fn replay_refuses_other_bytes_inputs_or_identities() {
    let base = base();
    let a = edit(&base, "a", "f.txt", &with_line(0, "ONE"));
    let b = edit(&base, "b", "f.txt", &with_line(4, "FIVE"));
    let reference = compose_text(&base, &[a.clone(), b.clone()]).unwrap();
    let saved = reference.materialize().read("f.txt").unwrap().to_vec();
    let id = reference.id();
    let replay = |changes: &[Change], expected: CandidateId, bytes: Option<&[u8]>| {
        replay_text(&base, changes, expected, |_| bytes.map(<[u8]>::to_vec))
    };
    assert!(replay(&[a.clone(), b.clone()], id, Some(&saved)).is_some());
    // Damaged or different merged bytes.
    assert!(replay(&[a.clone(), b.clone()], id, Some(b"ONE\n")).is_none());
    // No saved bytes: the edit-edit conflict remains.
    assert!(replay(&[a.clone(), b.clone()], id, None).is_none());
    // Different inputs that the saved bytes would still satisfy.
    let other = edit(&base, "b", "f.txt", &with_line(3, "FOUR"));
    assert!(replay(&[a.clone(), other], id, Some(&saved)).is_none());
    assert!(replay(std::slice::from_ref(&a), id, Some(&saved)).is_none());
    // Another expected identity, including the plain one of a decision.
    let conflict = conflicts(compose(&base, &[a.clone(), b.clone()]).unwrap_err()).remove(0);
    let chosen = compose_with(
        &base,
        &[a.clone(), b.clone()],
        &[conflict.choose("a").unwrap()],
    )
    .unwrap();
    assert!(replay(&[a.clone(), b.clone()], chosen.id(), Some(&saved)).is_none());
    assert!(replay(&[a, b], CandidateId::for_snapshot(&base), Some(&saved)).is_none());
}

#[test]
fn replay_of_a_clean_composition_never_asks_for_bytes() {
    let base = base();
    let changes = [
        edit(&base, "a", "f.txt", &with_line(0, "ONE")),
        edit(&base, "b", "other.txt", "OTHER\n"),
    ];
    let plain = compose(&base, &changes).unwrap();
    let replayed = replay_text(&base, &changes, plain.id(), |path| {
        panic!("asked for {path}")
    })
    .unwrap();
    assert_eq!(replayed.id(), plain.id());
    assert_eq!(replayed.materialize(), plain.materialize());

    // Other conflicts are never offered to the callback.
    let deleted = {
        let mut ws = base.fork("b");
        ws.delete("f.txt").unwrap();
        ws.change()
    };
    let changes = [edit(&base, "a", "f.txt", &with_line(0, "ONE")), deleted];
    assert!(
        replay_text(&base, &changes, plain.id(), |path| panic!(
            "asked for {path}"
        ))
        .is_none()
    );
}

#[test]
fn replay_preserves_a_review_that_newer_merge_rules_would_refuse() {
    // Captured by litze try at 19ecb85. That build treated the sign
    // and magnitude as separate edits and froze x = 20.
    let saved: CandidateId = "7bb0d30f10f9ef18f3131d49213de5722ef071ac831097f430a33521157e1d75"
        .parse()
        .unwrap();
    let base = Snapshot::new([("settings", "x = -10\n")]);
    let changes = [
        edit(&base, "aaa", "settings", "x = 10\n"),
        edit(&base, "bbb", "settings", "x = -20\n"),
    ];
    assert!(matches!(
        compose_text(&base, &changes),
        Err(ComposeError::Conflicts(_))
    ));
    let replayed = replay_text(&base, &changes, saved, |path| {
        assert_eq!(path, "settings");
        Some(b"x = 20\n".to_vec())
    })
    .unwrap();
    assert_eq!(replayed.id(), saved);
    assert_eq!(replayed.read("settings"), Some(&b"x = 20\n"[..]));
}
