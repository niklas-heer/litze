//! Domain behaviour of the store over an in-memory backend.

use std::collections::BTreeMap;
use std::io;

use litze::{
    CandidateId, Change, Check, ComposeError, DecisionId, Resolution, RevisionId, Snapshot,
    compose, compose_with,
};
use litze_store::{Backend, Error, Store};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A flat map of names to bytes with one private stage.
#[derive(Debug, Default)]
struct Memory {
    files: BTreeMap<String, Vec<u8>>,
    stage: Option<Vec<u8>>,
}

impl Backend for Memory {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.files.get(key).cloned())
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        Ok(self.files.keys().cloned().collect())
    }

    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stage = Some(bytes.to_vec());
        Ok(())
    }

    fn sync_staged(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn install(&mut self, key: &str) -> io::Result<()> {
        if self.files.contains_key(key) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let bytes = self.stage.clone().ok_or(io::ErrorKind::NotFound)?;
        self.files.insert(key.to_string(), bytes);
        Ok(())
    }

    fn clear_stage(&mut self) -> io::Result<()> {
        self.stage = None;
        Ok(())
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn base() -> Snapshot {
    Snapshot::new([("a.txt", "a\n"), ("b.txt", "b\n")])
}

fn change(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut workspace = base.fork(name);
    workspace.write(path, content);
    workspace.change()
}

fn pass(name: &str) -> Check {
    Check::new(name, |_| Ok(()))
}

/// A base, two stored changes that disagree on `a.txt` and a stored
/// decision that picks `left`.
struct Conflicted {
    store: Store<Memory>,
    base: Snapshot,
    left: Change,
    right: Change,
    decision: Resolution,
}

fn conflicted() -> Result<Conflicted, Box<dyn std::error::Error>> {
    let base = base();
    let left = change(&base, "left", "a.txt", "left\n");
    let right = change(&base, "right", "a.txt", "right\n");
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &[left.clone(), right.clone()])
    else {
        return Err("expected a conflict".into());
    };
    let decision = conflicts.first().ok_or("no conflict")?.choose("left")?;
    let mut store = Store::new(Memory::default());
    store.put_snapshot(&base)?;
    store.put_revision(&left)?;
    store.put_revision(&right)?;
    store.put_decision(&decision)?;
    Ok(Conflicted {
        store,
        base,
        left,
        right,
        decision,
    })
}

#[test]
fn records_round_trip() -> TestResult {
    let Conflicted {
        store,
        base,
        left,
        decision,
        ..
    } = conflicted()?;
    assert_eq!(store.snapshot(base.tree_id())?, base);
    assert_eq!(store.revision(left.revision_id())?, left);
    assert_eq!(store.decision(decision.id())?, decision);
    Ok(())
}

#[test]
fn writes_are_idempotent() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        decision,
        ..
    } = conflicted()?;
    let before = store.backend_mut().files.clone();
    store.put_snapshot(&base)?;
    store.put_revision(&left)?;
    store.put_decision(&decision)?;
    assert_eq!(store.backend_mut().files, before);
    Ok(())
}

#[test]
fn dependencies_must_be_stored_first() -> TestResult {
    let base = base();
    let left = change(&base, "left", "a.txt", "left\n");
    let mut store = Store::new(Memory::default());
    assert!(matches!(
        store.put_revision(&left),
        Err(Error::Missing { .. })
    ));

    let Conflicted { decision, .. } = conflicted()?;
    store.put_snapshot(&base)?;
    assert!(matches!(
        store.put_decision(&decision),
        Err(Error::Missing { .. })
    ));
    assert!(
        store
            .backend_mut()
            .files
            .keys()
            .all(|key| key.starts_with("tree-"))
    );
    Ok(())
}

#[test]
fn missing_and_damaged_records_fail_closed() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        ..
    } = conflicted()?;
    let other = Snapshot::new([("c.txt", "c\n")]);
    assert!(matches!(
        store.snapshot(other.tree_id()),
        Err(Error::Missing { .. })
    ));

    let tree_key = format!("tree-{}", base.tree_id());
    let good = store
        .backend_mut()
        .files
        .get(&tree_key)
        .cloned()
        .ok_or("missing")?;

    store
        .backend_mut()
        .files
        .insert(tree_key.clone(), b"{not json".to_vec());
    assert!(matches!(
        store.snapshot(base.tree_id()),
        Err(Error::Malformed { .. })
    ));
    // A damaged base also breaks every revision built on it.
    assert!(matches!(
        store.revision(left.revision_id()),
        Err(Error::Malformed { .. })
    ));

    let tampered = String::from_utf8(good.clone())?.replace("a\\n", "z\\n");
    store
        .backend_mut()
        .files
        .insert(tree_key.clone(), tampered.into_bytes());
    assert!(matches!(
        store.snapshot(base.tree_id()),
        Err(Error::Record { .. })
    ));

    // A valid record filed under another identity.
    store.backend_mut().files.insert(tree_key, good.clone());
    store.put_snapshot(&other)?;
    store
        .backend_mut()
        .files
        .insert(format!("tree-{}", other.tree_id()), good);
    assert!(matches!(
        store.snapshot(other.tree_id()),
        Err(Error::WrongId { .. })
    ));
    Ok(())
}

#[test]
fn misplaced_revision_and_decision_are_rejected() -> TestResult {
    let Conflicted {
        mut store,
        left,
        right,
        decision,
        ..
    } = conflicted()?;
    let files = &mut store.backend_mut().files;
    let left_bytes = files
        .get(&format!("revision-{}", left.revision_id()))
        .cloned()
        .ok_or("missing")?;
    files.insert(format!("revision-{}", right.revision_id()), left_bytes);
    assert!(matches!(
        store.revision(right.revision_id()),
        Err(Error::WrongId { .. })
    ));
    // The decision names the damaged participant, so it fails too.
    assert!(matches!(
        store.decision(decision.id()),
        Err(Error::WrongId { .. })
    ));
    Ok(())
}

#[test]
fn rewritten_decision_fails_its_identity() -> TestResult {
    let Conflicted {
        mut store,
        base,
        decision,
        ..
    } = conflicted()?;
    // Store the same participant names on another base and point the
    // decision record at them by rewriting its base.
    let other = Snapshot::new([("a.txt", "other\n")]);
    store.put_snapshot(&other)?;
    let key = format!("decision-{}", decision.id());
    let text = String::from_utf8(
        store
            .backend_mut()
            .files
            .get(&key)
            .cloned()
            .ok_or("missing")?,
    )?;
    let rewritten = text.replace(&base.tree_id().to_string(), &other.tree_id().to_string());
    store
        .backend_mut()
        .files
        .insert(key, rewritten.into_bytes());
    // The rewritten fields no longer derive the stored decision identity.
    assert!(matches!(
        store.decision(decision.id()),
        Err(Error::Record { .. })
    ));
    Ok(())
}

#[test]
fn publish_and_release_round_trip() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        right,
        decision,
    } = conflicted()?;
    let candidate = compose_with(
        &base,
        &[left.clone(), right.clone()],
        std::slice::from_ref(&decision),
    )?;
    let checks = [pass("build"), pass("test")];
    let checked = candidate.check(&[&checks[0], &checks[1]]);

    // Inputs arrive unsorted; the release stores them sorted.
    let release = store.publish(
        &checked,
        base.tree_id(),
        &[right.revision_id(), left.revision_id()],
        &[decision.id()],
    )?;
    let mut revisions = vec![left.revision_id(), right.revision_id()];
    revisions.sort_unstable();
    assert_eq!(release.revisions, revisions);
    assert_eq!(release.decisions, vec![decision.id()]);
    assert_eq!(release.candidate, candidate.id());
    assert_eq!(release.evidence, checked.evidence_id());
    assert_eq!(release.tree, candidate.materialize().tree_id());
    assert_eq!(release.checks, vec!["build", "test"]);
    assert_eq!(store.release(candidate.id())?, release);

    // A fresh caller only knows the release key. Recover a base and
    // save the next generation without access to the original workspace.
    let mut next = Store::new(Memory {
        files: store.backend_mut().files.clone(),
        stage: None,
    });
    let (receipt, restored) = next.restore(release.candidate)?;
    assert_eq!(receipt, release);
    assert_eq!(restored, candidate.materialize());
    let saved = next.put_snapshot(&restored)?;
    let follow_up = change(&restored, "follow-up", "next", "more");
    let id = next.put_revision(&follow_up)?;
    assert_eq!(next.revision(id)?.base_tree(), saved);
    assert_eq!(next.release(release.candidate)?, release);

    // Retrying with the same inputs and evidence is a no-op.
    let before = store.backend_mut().files.clone();
    let again = store.publish(&checked, base.tree_id(), &revisions, &[decision.id()])?;
    assert_eq!(again, release);
    assert_eq!(store.backend_mut().files, before);

    // Other evidence for the same candidate is refused.
    let other = candidate.check(&[&checks[0]]);
    assert!(matches!(
        store.publish(&other, base.tree_id(), &revisions, &[decision.id()]),
        Err(Error::ReleaseConflict { .. })
    ));
    assert_eq!(store.release(candidate.id())?, release);
    Ok(())
}

#[test]
fn publish_requires_passing_checks() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        ..
    } = conflicted()?;
    let candidate = compose(&base, std::slice::from_ref(&left))?;
    let inputs = [left.revision_id()];
    let none = candidate.check(&[]);
    assert!(matches!(
        store.publish(&none, base.tree_id(), &inputs, &[]),
        Err(Error::NotPassed)
    ));
    let fail = Check::new("lint", |_| Err("no".to_string()));
    let failed = candidate.check(&[&pass("build"), &fail]);
    assert!(matches!(
        store.publish(&failed, base.tree_id(), &inputs, &[]),
        Err(Error::NotPassed)
    ));
    assert_eq!(store.rebuild()?.releases, Vec::<CandidateId>::new());
    Ok(())
}

#[test]
fn publish_rejects_wrong_incomplete_or_unstored_inputs() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        right,
        decision,
    } = conflicted()?;
    let candidate = compose_with(
        &base,
        &[left.clone(), right.clone()],
        std::slice::from_ref(&decision),
    )?;
    let check = pass("build");
    let checked = candidate.check(&[&check]);
    let both = [left.revision_id(), right.revision_id()];

    // Missing the decision: the stored inputs conflict.
    assert!(matches!(
        store.publish(&checked, base.tree_id(), &both, &[]),
        Err(Error::Compose(ComposeError::Conflicts(_)))
    ));
    // Missing a revision: the decision goes stale.
    assert!(matches!(
        store.publish(
            &checked,
            base.tree_id(),
            &[left.revision_id()],
            &[decision.id()]
        ),
        Err(Error::Compose(ComposeError::StaleResolutions(_)))
    ));
    // A composable subset is another candidate.
    assert!(matches!(
        store.publish(&checked, base.tree_id(), &[left.revision_id()], &[]),
        Err(Error::CandidateMismatch { .. })
    ));
    // Repeated input.
    assert!(matches!(
        store.publish(
            &checked,
            base.tree_id(),
            &[left.revision_id(), left.revision_id(), right.revision_id()],
            &[decision.id()],
        ),
        Err(Error::InvalidInput { .. })
    ));
    // An unstored newer revision of a participant.
    let newer = change(&base, "right", "a.txt", "right again\n");
    assert!(matches!(
        store.publish(
            &checked,
            base.tree_id(),
            &[left.revision_id(), newer.revision_id()],
            &[decision.id()],
        ),
        Err(Error::Missing { .. })
    ));
    // An unstored decision.
    assert!(matches!(
        store.publish(
            &checked,
            base.tree_id(),
            &both,
            &[DecisionId::from_bytes([0; 32])]
        ),
        Err(Error::Missing { .. })
    ));
    // The wrong base.
    let other = Snapshot::new([("c.txt", "c\n")]);
    store.put_snapshot(&other)?;
    assert!(matches!(
        store.publish(&checked, other.tree_id(), &both, &[decision.id()]),
        Err(Error::Inconsistent { .. })
    ));
    assert_eq!(store.rebuild()?.releases, Vec::<CandidateId>::new());
    Ok(())
}

#[test]
fn stale_input_is_a_different_candidate() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        ..
    } = conflicted()?;
    let candidate = compose(&base, std::slice::from_ref(&left))?;
    let check = pass("build");
    let checked = candidate.check(&[&check]);
    let newer = change(&base, "left", "a.txt", "newer\n");
    store.put_revision(&newer)?;
    assert!(matches!(
        store.publish(&checked, base.tree_id(), &[newer.revision_id()], &[]),
        Err(Error::CandidateMismatch { .. })
    ));
    Ok(())
}

#[test]
fn tampered_release_fails_closed() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        ..
    } = conflicted()?;
    let candidate = compose(&base, std::slice::from_ref(&left))?;
    let check = pass("build");
    let release = store.publish(
        &candidate.check(&[&check]),
        base.tree_id(),
        &[left.revision_id()],
        &[],
    )?;
    let key = format!("release-{}", release.candidate);
    let text = String::from_utf8(
        store
            .backend_mut()
            .files
            .get(&key)
            .cloned()
            .ok_or("missing")?,
    )?;

    let renamed = text.replace("\"build\"", "\"other\"");
    store
        .backend_mut()
        .files
        .insert(key.clone(), renamed.into_bytes());
    assert!(matches!(
        store.release(release.candidate),
        Err(Error::Inconsistent { .. })
    ));
    assert!(store.rebuild().is_err());

    let wrong_tree = text.replace(&release.tree.to_string(), &base.tree_id().to_string());
    store
        .backend_mut()
        .files
        .insert(key.clone(), wrong_tree.into_bytes());
    assert!(matches!(
        store.release(release.candidate),
        Err(Error::Inconsistent { .. })
    ));

    let extra = text.replacen('{', "{\"extra\":1,", 1);
    store
        .backend_mut()
        .files
        .insert(key.clone(), extra.into_bytes());
    assert!(matches!(
        store.release(release.candidate),
        Err(Error::Malformed { .. })
    ));

    // The release's dependencies are checked too.
    store.backend_mut().files.insert(key, text.into_bytes());
    store
        .backend_mut()
        .files
        .remove(&format!("revision-{}", left.revision_id()));
    assert!(matches!(
        store.release(release.candidate),
        Err(Error::Missing { .. })
    ));
    Ok(())
}

#[test]
fn rebuild_lists_every_record_sorted_and_reproducibly() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        right,
        decision,
    } = conflicted()?;
    let candidate = compose_with(
        &base,
        &[left.clone(), right.clone()],
        std::slice::from_ref(&decision),
    )?;
    let check = pass("build");
    store.publish(
        &candidate.check(&[&check]),
        base.tree_id(),
        &[left.revision_id(), right.revision_id()],
        &[decision.id()],
    )?;

    let before = store.backend_mut().files.clone();
    let index = store.rebuild()?;
    assert_eq!(store.backend_mut().files, before, "rebuild must not write");
    assert_eq!(index.snapshots, vec![base.tree_id()]);
    let mut revisions: Vec<RevisionId> = vec![left.revision_id(), right.revision_id()];
    revisions.sort_unstable();
    assert_eq!(index.revisions, revisions);
    assert_eq!(index.decisions, vec![decision.id()]);
    assert_eq!(index.releases, vec![candidate.id()]);

    // The same records in a fresh store give the same index.
    let copy = Store::new(Memory {
        files: before,
        stage: None,
    });
    assert_eq!(copy.rebuild()?, index);
    Ok(())
}

#[test]
fn rebuild_rejects_unknown_names_and_bad_records() -> TestResult {
    let Conflicted { mut store, .. } = conflicted()?;
    for name in [
        "notes.txt",
        "tree-XYZ",
        "blob-00",
        "tree-",
        ".litze-tmp-orphan",
    ] {
        store
            .backend_mut()
            .files
            .insert(name.to_string(), Vec::new());
        assert!(
            matches!(store.rebuild(), Err(Error::UnexpectedKey { .. })),
            "{name}"
        );
        store.backend_mut().files.remove(name);
    }

    let orphan = format!("decision-{}", DecisionId::from_bytes([7; 32]));
    store.backend_mut().files.insert(orphan, b"{}".to_vec());
    assert!(matches!(store.rebuild(), Err(Error::Malformed { .. })));
    Ok(())
}

#[test]
fn reads_never_write() -> TestResult {
    let Conflicted {
        store,
        base,
        left,
        decision,
        ..
    } = conflicted()?;
    let before = store.into_backend();
    let snapshot = before.files.clone();
    let store = Store::new(before);
    store.snapshot(base.tree_id())?;
    store.revision(left.revision_id())?;
    store.decision(decision.id())?;
    store.rebuild()?;
    let _ = store.release(CandidateId::from_bytes([1; 32]));
    assert_eq!(store.into_backend().files, snapshot);
    Ok(())
}

#[test]
fn retries_diagnose_corruption_without_replacing_damaged_records() -> TestResult {
    let Conflicted {
        mut store,
        base,
        left,
        right,
        decision,
    } = conflicted()?;
    let revisions = [left.revision_id(), right.revision_id()];
    let decisions = [decision.id()];
    let candidate = compose_with(
        &base,
        &[left.clone(), right],
        std::slice::from_ref(&decision),
    )?;
    let checked = candidate.check(&[&pass("test")]);
    let release = store.publish(&checked, base.tree_id(), &revisions, &decisions)?;
    for (name, id) in [
        ("tree", base.tree_id().to_string()),
        ("revision", left.revision_id().to_string()),
        ("decision", decision.id().to_string()),
        ("release", release.candidate.to_string()),
    ] {
        let key = format!("{name}-{id}");
        let broken = b"{corrupt".to_vec();
        let original = store
            .backend_mut()
            .files
            .insert(key.clone(), broken.clone())
            .ok_or("missing target")?;
        let err = match name {
            "tree" => store.put_snapshot(&base).err(),
            "revision" => store.put_revision(&left).err(),
            "decision" => store.put_decision(&decision).err(),
            _ => store
                .publish(&checked, base.tree_id(), &revisions, &decisions)
                .err(),
        };
        assert!(
            matches!(err, Some(Error::Malformed {key: ref record, ..}) if record == &key),
            "{err:?}"
        );
        assert_eq!(
            store.backend_mut().files.insert(key, original),
            Some(broken)
        );
    }
    let key = format!("release-{}", release.candidate);
    store
        .backend_mut()
        .files
        .get_mut(&key)
        .ok_or("missing release")?
        .push(b' ');
    assert!(matches!(
        store.publish(&checked, base.tree_id(), &revisions, &decisions),
        Err(Error::Inconsistent { .. })
    ));
    Ok(())
}
