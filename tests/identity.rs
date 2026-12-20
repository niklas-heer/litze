//! Stable identities, rename-preserving composition and portable records.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use litze::{
    BlobId, Change, Check, ComposeError, ConflictKind, Content, Edit, RecordError, RevisionId,
    Snapshot, SnapshotRecord, View, WorkspaceError, compose,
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

#[test]
fn identities_are_pinned_across_processes() {
    // Golden values: a change to the canonical encoding must bump its version.
    let base = base();
    assert_eq!(
        base.tree_id().to_string(),
        "136dba4ad37b37aefd1830c1ccbd7bebfb3cb3cb2fc1d4a34cfbe33a439a8c03",
        "tree identity changed"
    );
    let mut work = base.fork("w");
    work.write("a.txt", "A");
    work.rename("b.txt", "d.txt").unwrap();
    assert_eq!(
        work.change().revision_id().to_string(),
        "1e4dca8374536372f55ecf389a7a411f4231c0358ce167cea91d96da3e76494f",
        "revision identity changed"
    );
    assert_eq!(
        BlobId::of(b"alpha").to_string(),
        "6aaba3c812f3fe48e5e5b67ba796c87a065667685b777721a2449a30c3714500",
        "blob identity changed"
    );
}

#[test]
fn identities_ignore_input_order_and_reconstruction() {
    let a = Snapshot::new([("x", "1"), ("y", "2")]);
    let b = Snapshot::new([("y", "2"), ("x", "1")]);
    assert_eq!(a.tree_id(), b.tree_id());
    assert_eq!(a.file_id("x"), b.file_id("x"));
    assert_ne!(a.file_id("x"), a.file_id("y"));

    let build = |order: &[&str]| {
        let mut work = a.fork("w");
        for step in order {
            match *step {
                "write" => work.write("x", "new"),
                "rename" => work.rename("y", "z").unwrap(),
                "add" => work.write("n", "fresh"),
                _ => unreachable!(),
            }
        }
        work.change()
    };
    let reference = build(&["write", "rename", "add"]);
    for order in permutations(&["write", "rename", "add"]) {
        let change = build(&order);
        assert_eq!(change.revision_id(), reference.revision_id());
        assert_eq!(change.change_id(), reference.change_id());
    }

    let id = reference.revision_id();
    assert_eq!(id.to_string().len(), 64);
    assert_eq!(id.to_string().parse::<RevisionId>().unwrap(), id);
    assert!("not hex".parse::<RevisionId>().is_err());
}

#[test]
fn equal_files_from_different_histories_have_distinct_identities() {
    let base = base();
    let mut moved = base.fork("w");
    moved.rename("a.txt", "z.txt").unwrap();
    let mut copied = base.fork("w");
    copied.delete("a.txt").unwrap();
    copied.write("z.txt", "alpha");

    let (moved, copied) = (moved.change(), copied.change());
    assert_eq!(moved.change_id(), copied.change_id(), "same goal");
    assert_ne!(moved.revision_id(), copied.revision_id());

    let one = compose(&base, std::slice::from_ref(&moved)).unwrap();
    let two = compose(&base, std::slice::from_ref(&copied)).unwrap();
    assert_ne!(one.id(), two.id());
    let (one, two) = (one.materialize(), two.materialize());
    assert_eq!(one.id(), two.id(), "same bytes, same content fingerprint");
    assert_ne!(one.tree_id(), two.tree_id(), "different file identities");
    assert_eq!(one.file_id("z.txt"), base.file_id("a.txt"));
    assert_ne!(two.file_id("z.txt"), base.file_id("a.txt"));

    // The same edits under another workspace name are another revision.
    let mut other = base.fork("v");
    other.rename("a.txt", "z.txt").unwrap();
    assert_ne!(other.change().revision_id(), moved.revision_id());
}

#[test]
fn copies_are_new_files() {
    let base = base();
    let mut work = base.fork("w");
    work.write("copy.txt", "alpha");
    let snapshot = compose(&base, &[work.change()]).unwrap().materialize();
    assert_ne!(snapshot.file_id("copy.txt"), snapshot.file_id("a.txt"));
    assert_eq!(snapshot.file_id("a.txt"), base.file_id("a.txt"));
    assert_eq!(snapshot.blob_id("copy.txt"), snapshot.blob_id("a.txt"));
}

#[test]
fn workspace_renames_track_identity() {
    let base = base();
    let mut work = base.fork("w");
    assert_eq!(
        work.rename("nope", "x"),
        Err(WorkspaceError::Missing {
            path: "nope".into()
        })
    );
    assert_eq!(
        work.rename("a.txt", "b.txt"),
        Err(WorkspaceError::Exists {
            path: "b.txt".into()
        })
    );

    work.rename("a.txt", "x.txt").unwrap();
    work.rename("x.txt", "y.txt").unwrap();
    assert_eq!(work.read_str("y.txt"), Some("alpha"));
    assert_eq!(work.read("a.txt"), None);
    assert_eq!(work.renames().collect::<Vec<_>>(), [("a.txt", "y.txt")]);
    work.rename("y.txt", "a.txt").unwrap();
    assert!(work.change().is_empty(), "renaming back restores the base");

    work.rename("a.txt", "x.txt").unwrap();
    work.revert("x.txt");
    assert!(
        work.change().is_empty(),
        "reverting the target undoes the move"
    );
    work.rename("a.txt", "x.txt").unwrap();
    work.revert("a.txt");
    assert!(
        work.change().is_empty(),
        "reverting the source undoes the move"
    );

    // A new file at the vacated path is a different file.
    work.rename("a.txt", "x.txt").unwrap();
    work.write("a.txt", "alpha");
    let snapshot = compose(&base, &[work.change()]).unwrap().materialize();
    assert_eq!(snapshot.file_id("x.txt"), base.file_id("a.txt"));
    assert_ne!(snapshot.file_id("a.txt"), base.file_id("a.txt"));

    // Deleting a renamed file deletes the original.
    let mut gone = base.fork("g");
    gone.rename("a.txt", "x.txt").unwrap();
    gone.delete("x.txt").unwrap();
    assert_eq!(gone.renames().count(), 0);
    let mut plain = base.fork("g");
    plain.delete("a.txt").unwrap();
    assert_eq!(gone.change().revision_id(), plain.change().revision_id());
}

#[test]
fn renames_and_edits_of_one_file_combine_in_any_order() {
    let base = base();
    let mut mover = base.fork("mover");
    mover.rename("a.txt", "docs/a.txt").unwrap();
    let mut editor = base.fork("editor");
    editor.write("a.txt", "edited");
    let mut other = base.fork("other");
    other.write("b.txt", "B");
    let changes = [mover.change(), editor.change(), other.change()];
    let before = changes.clone();

    let reference = compose(&base, &changes).unwrap();
    assert_eq!(reference.read_str("docs/a.txt"), Some("edited"));
    assert_eq!(reference.read("a.txt"), None);
    assert_eq!(reference.read_str("b.txt"), Some("B"));
    let snapshot = reference.materialize();
    assert_eq!(snapshot.file_id("docs/a.txt"), base.file_id("a.txt"));

    for order in permutations(&changes) {
        let candidate = compose(&base, &order).unwrap();
        assert_eq!(candidate.id(), reference.id());
        assert_eq!(candidate.materialize(), snapshot);
    }
    assert_eq!(changes, before, "inputs are untouched");
}

#[test]
fn divergent_renames_deletes_and_collisions_are_explicit() {
    let base = base();
    let mut left = base.fork("left");
    left.rename("a.txt", "left.txt").unwrap();
    let mut right = base.fork("right");
    right.rename("a.txt", "right.txt").unwrap();
    let found = conflicts(compose(&base, &[left.change(), right.change()]).unwrap_err());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, ConflictKind::RenameRename);
    assert_eq!(found[0].path, "a.txt");
    assert_eq!(found[0].file(), base.file_id("a.txt"));
    assert_eq!(
        found[0].moves(),
        [
            ("left".to_string(), "left.txt".to_string()),
            ("right".to_string(), "right.txt".to_string())
        ]
    );

    let mut deleter = base.fork("deleter");
    deleter.delete("a.txt").unwrap();
    let found = conflicts(compose(&base, &[left.change(), deleter.change()]).unwrap_err());
    assert_eq!(found[0].kind, ConflictKind::DeleteRename);
    assert_eq!(found[0].sides[0], ("deleter".into(), Edit::Delete));

    let mut creator = base.fork("creator");
    creator.write("left.txt", "new file");
    let found = conflicts(compose(&base, &[left.change(), creator.change()]).unwrap_err());
    assert_eq!(found.len(), 1);
    let collision = &found[0];
    assert_eq!(collision.kind, ConflictKind::Collision);
    assert_eq!(collision.path, "left.txt");
    assert_eq!(collision.file(), None);
    let sides: Vec<(&str, Option<&str>)> = collision
        .sides
        .iter()
        .map(|(name, edit)| {
            let Edit::Write(blob) = edit else { panic!() };
            (name.as_str(), std::str::from_utf8(blob).ok())
        })
        .collect();
    assert_eq!(
        sides,
        [("creator", Some("new file")), ("left", Some("alpha"))]
    );

    let mut both = base.fork("both");
    both.rename("b.txt", "left.txt").unwrap();
    let found = conflicts(compose(&base, &[left.change(), both.change()]).unwrap_err());
    assert_eq!(found[0].kind, ConflictKind::Collision);
    assert_eq!(found[0].occupants().len(), 2);
}

#[test]
fn a_rename_with_an_edit_never_drops_the_other_edit() {
    let base = base();
    let mut a = base.fork("a");
    a.rename("a.txt", "moved.txt").unwrap();
    a.write("moved.txt", "from a");
    let mut b = base.fork("b");
    b.write("a.txt", "from b");
    let found = conflicts(compose(&base, &[a.change(), b.change()]).unwrap_err());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, ConflictKind::EditEdit);
    assert_eq!(found[0].sides.len(), 2);
    assert_eq!(
        found[0].sides[1],
        ("b".into(), Edit::Write("from b".as_bytes().into()))
    );
    assert_eq!(
        found[0].moves(),
        [("a".to_string(), "moved.txt".to_string())]
    );
}

#[test]
fn renamed_files_keep_identity_across_generations() {
    let base = base();
    let mut first = base.fork("first");
    first.rename("a.txt", "x.txt").unwrap();
    let next = compose(&base, &[first.change()]).unwrap().materialize();

    let mut mover = next.fork("mover");
    mover.rename("x.txt", "y.txt").unwrap();
    let mut editor = next.fork("editor");
    editor.write("x.txt", "edited");
    let last = compose(&next, &[mover.change(), editor.change()])
        .unwrap()
        .materialize();
    assert_eq!(last.read_str("y.txt"), Some("edited"));
    assert_eq!(last.file_id("y.txt"), base.file_id("a.txt"));
}

#[test]
fn snapshot_records_round_trip_and_reject_tampering() {
    let base = base();
    let mut work = base.fork("w");
    work.rename("a.txt", "x.txt").unwrap();
    work.write("bin", [0_u8, 159, 255]);
    let snapshot = compose(&base, &[work.change()]).unwrap().materialize();

    let json = serde_json::to_string(&snapshot.to_record()).unwrap();
    let record: SnapshotRecord = serde_json::from_str(&json).unwrap();
    let restored = Snapshot::from_record(&record).unwrap();
    assert_eq!(restored, snapshot);
    assert_eq!(restored.tree_id(), snapshot.tree_id());
    assert_eq!(restored.file_id("x.txt"), base.file_id("a.txt"));
    assert_eq!(restored.read("bin"), Some(&[0_u8, 159, 255][..]));
    assert!(json.contains("\"hex\":\"009fff\""));

    let mut bad = record.clone();
    bad.files[0].content = Content::Text("tampered".into());
    assert!(matches!(
        Snapshot::from_record(&bad),
        Err(RecordError::BlobMismatch { .. })
    ));
    let mut bad = record.clone();
    bad.files[0].file = bad.files[1].file;
    assert!(matches!(
        Snapshot::from_record(&bad),
        Err(RecordError::DuplicateFile { .. })
    ));
    let mut bad = record.clone();
    bad.files[0].file = base.file_id("c.txt").unwrap();
    bad.files.retain(|file| file.path != "c.txt");
    assert!(matches!(
        Snapshot::from_record(&bad),
        Err(RecordError::TreeMismatch { .. })
    ));
    let mut bad = record;
    bad.format = 2;
    assert_eq!(
        Snapshot::from_record(&bad),
        Err(RecordError::UnsupportedFormat { found: 2 })
    );
}

#[test]
fn revision_records_replay_with_renames() {
    let base = base();
    let mut work = base.fork("w");
    work.rename("a.txt", "x.txt").unwrap();
    work.write("x.txt", "moved and edited");
    work.rename("b.txt", "a.txt").unwrap();
    work.delete("c.txt").unwrap();
    work.write("new.txt", "fresh");
    let change = work.change();

    let json = serde_json::to_string_pretty(&change.to_record()).unwrap();
    let record = serde_json::from_str(&json).unwrap();
    let replayed = Change::from_record(&base, &record).unwrap();
    assert_eq!(replayed, change);
    assert_eq!(replayed.revision_id(), change.revision_id());
    assert_eq!(
        replayed.renames().collect::<Vec<_>>(),
        [("a.txt", "x.txt"), ("b.txt", "a.txt")]
    );

    // Composition sees the same identities after replay.
    let mut editor = base.fork("editor");
    editor.write("b.txt", "edited b");
    let candidate = compose(&base, &[replayed, editor.change()]).unwrap();
    assert_eq!(candidate.read_str("a.txt"), Some("edited b"));

    let other = Snapshot::new([("a.txt", "other")]);
    assert!(matches!(
        Change::from_record(&other, &record),
        Err(RecordError::BaseMismatch { .. })
    ));
    let mut bad = record.clone();
    bad.name = "renamed".into();
    assert!(matches!(
        Change::from_record(&base, &bad),
        Err(RecordError::ChangeMismatch { .. })
    ));
    let mut bad = record.clone();
    bad.revision = change.change_id().to_string().parse().unwrap();
    assert!(matches!(
        Change::from_record(&base, &bad),
        Err(RecordError::RevisionMismatch { .. })
    ));
    let mut bad = record.clone();
    let edited = bad.ops.iter_mut().find(|op| op.content.is_some()).unwrap();
    edited.content = Some(Content::Text("swapped".into()));
    assert!(matches!(
        Change::from_record(&base, &bad),
        Err(RecordError::BlobMismatch { .. })
    ));
    let mut bad = record.clone();
    bad.ops.retain(|op| op.to.is_some());
    assert!(matches!(
        Change::from_record(&base, &bad),
        Err(RecordError::NotCanonical | RecordError::RevisionMismatch { .. })
    ));
    let mut bad = record;
    let first = bad.ops[0].clone();
    bad.ops.push(first);
    assert!(matches!(
        Change::from_record(&base, &bad),
        Err(RecordError::DuplicateFile { .. })
    ));
}

#[test]
fn non_canonical_replays_are_rejected() {
    // "Delete c.txt and create a new c.txt" is canonically an edit of c.txt,
    // so a record claiming the former must not replay.
    let base = base();
    let mut work = base.fork("w");
    work.rename("c.txt", "moved.txt").unwrap();
    work.write("c.txt", "fresh");
    let mut record = work.change().to_record();
    let moved = record
        .ops
        .iter_mut()
        .find(|op| op.from.as_deref() == Some("c.txt"))
        .unwrap();
    moved.to = None;
    assert_eq!(
        Change::from_record(&base, &record),
        Err(RecordError::NotCanonical)
    );
}

#[test]
fn candidate_and_evidence_identities_bind_inputs_and_outcomes() {
    let base = base();
    let mut a = base.fork("a");
    a.write("a.txt", "A");
    let mut b = base.fork("b");
    b.write("b.txt", "B");
    let ab = compose(&base, &[a.change(), b.change()]).unwrap();
    let ba = compose(&base, &[b.change(), a.change()]).unwrap();
    assert_eq!(ab.id(), ba.id());
    assert_ne!(ab.id(), compose(&base, &[a.change()]).unwrap().id());
    assert_eq!(
        ab.revisions().collect::<Vec<_>>(),
        [
            ("a", a.change().revision_id()),
            ("b", b.change().revision_id())
        ]
    );

    let pass = Check::new("rule", |_: &dyn View| Ok(()));
    let fail = Check::new("rule", |_: &dyn View| Err("no".into()));
    let renamed = Check::new("other", |_: &dyn View| Ok(()));
    let passed = ab.check(&[&pass]);
    assert_eq!(passed.candidate_id(), ab.id());
    assert_eq!(passed.evidence_id(), ba.check(&[&pass]).evidence_id());
    assert_ne!(passed.evidence_id(), ab.check(&[&fail]).evidence_id());
    assert_ne!(passed.evidence_id(), ab.check(&[&renamed]).evidence_id());
    assert_ne!(passed.evidence_id(), ab.check(&[]).evidence_id());
    let alone = compose(&base, &[a.change()]).unwrap();
    assert_ne!(passed.evidence_id(), alone.check(&[&pass]).evidence_id());
}

#[test]
fn checking_a_snapshot_has_no_synthetic_revision() {
    let a = base();
    let b = base();
    let baseline = litze::CandidateId::for_snapshot(&a);
    assert_eq!(baseline, litze::CandidateId::for_snapshot(&b));
    let unchanged = compose(&a, &[a.fork("empty draft").change()]).unwrap();
    assert_eq!(unchanged.materialize().tree_id(), a.tree_id());
    assert_ne!(unchanged.id(), baseline);
    assert_ne!(
        litze::CandidateId::for_snapshot(&Snapshot::new([("a.txt", "different")])),
        baseline
    );
    assert!(matches!(compose(&a, &[]), Err(ComposeError::Empty)));
}
