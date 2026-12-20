//! Replication of validated records between trusted stores.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    missing_docs
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use litze::{Change, Check, ComposeError, Resolution, Snapshot, compose, compose_with};
use litze_store::{Backend, Disk, Error, RecordKey, Release, Store};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A flat map of names to bytes that counts reads and barriers and can
/// fail the barrier after an install, leaving the outcome ambiguous to the
/// caller.
#[derive(Debug, Default)]
struct Memory {
    files: BTreeMap<String, Vec<u8>>,
    reads: RefCell<BTreeMap<String, usize>>,
    stage: Option<Vec<u8>>,
    syncs: usize,
    installs: usize,
    fail_next_sync_after_install: bool,
    installed_since_sync: bool,
}

impl Backend for Memory {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        *self.reads.borrow_mut().entry(key.to_string()).or_default() += 1;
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
            return Err(ErrorKind::AlreadyExists.into());
        }
        let bytes = self.stage.clone().ok_or(ErrorKind::NotFound)?;
        self.files.insert(key.to_string(), bytes);
        self.installs += 1;
        self.installed_since_sync = true;
        Ok(())
    }

    fn clear_stage(&mut self) -> io::Result<()> {
        self.stage = None;
        Ok(())
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        if self.fail_next_sync_after_install && self.installed_since_sync {
            self.fail_next_sync_after_install = false;
            return Err(io::Error::other("lost barrier"));
        }
        self.installed_since_sync = false;
        self.syncs += 1;
        Ok(())
    }
}

impl Memory {
    /// How often `key` was read since the last call, then resets the count.
    fn take_reads(&self, key: &str) -> usize {
        self.reads.borrow_mut().remove(key).unwrap_or(0)
    }

    /// The single stored name that starts with `prefix`.
    fn name(&self, prefix: &str) -> String {
        let mut names = self.files.keys().filter(|name| name.starts_with(prefix));
        let name = names.next().unwrap().clone();
        assert!(names.next().is_none(), "several {prefix} records");
        name
    }
}

fn pass(name: &str) -> Check {
    Check::new(name, |_| Ok(()))
}

fn change(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut workspace = base.fork(name);
    workspace.write(path, content);
    workspace.change()
}

/// A store with a base, two conflicting drafts, a decision, an unrelated
/// draft and a release of the resolved candidate.
struct Source {
    store: Store<Memory>,
    base: Snapshot,
    left: Change,
    right: Change,
    decision: Resolution,
    release: Release,
}

fn source() -> Source {
    let base = Snapshot::new([("a.txt", "a\n"), ("b.txt", "b\n")]);
    let left = change(&base, "left", "a.txt", "left\n");
    let right = change(&base, "right", "a.txt", "right\n");
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &[left.clone(), right.clone()])
    else {
        panic!("expected a conflict");
    };
    let decision = conflicts[0].choose("left").unwrap();
    let mut store = Store::new(Memory::default());
    store.put_snapshot(&base).unwrap();
    store.put_revision(&left).unwrap();
    store.put_revision(&right).unwrap();
    store.put_decision(&decision).unwrap();
    let release = publish(
        &mut store,
        &base,
        &left,
        &right,
        &decision,
        &["build", "test"],
    );
    Source {
        store,
        base,
        left,
        right,
        decision,
        release,
    }
}

fn publish(
    store: &mut Store<impl Backend>,
    base: &Snapshot,
    left: &Change,
    right: &Change,
    decision: &Resolution,
    checks: &[&str],
) -> Release {
    let changes = [left.clone(), right.clone()];
    let candidate = compose_with(base, &changes, std::slice::from_ref(decision)).unwrap();
    let checks: Vec<Check> = checks.iter().map(|name| pass(name)).collect();
    let refs: Vec<&Check> = checks.iter().collect();
    let checked = candidate.check(&refs);
    store
        .publish(
            &checked,
            base.tree_id(),
            &[left.revision_id(), right.revision_id()],
            &[decision.id()],
        )
        .unwrap()
}

fn copy_all(from: &mut Store<impl Backend>, to: &mut Store<impl Backend>) -> Vec<RecordKey> {
    let keys = from.inventory().unwrap();
    for &key in &keys {
        let bytes = from.export_record(key).unwrap();
        to.import_record(key, &bytes).unwrap();
    }
    keys
}

fn release_key(release: &Release) -> RecordKey {
    RecordKey::Release {
        candidate: release.candidate,
        evidence: release.evidence,
    }
}

/// Replaces the first occurrence of `from` in the record's JSON text.
fn edit(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.contains(from), "{from} not in {text}");
    text.replacen(from, to, 1).into_bytes()
}

#[test]
fn inventory_lists_every_kind_dependencies_first() {
    let mut src = source();
    let keys = src.store.inventory().unwrap();
    let mut revisions = [src.left.revision_id(), src.right.revision_id()];
    revisions.sort_unstable();
    assert_eq!(
        keys,
        vec![
            RecordKey::Tree(src.base.tree_id()),
            RecordKey::Revision(revisions[0]),
            RecordKey::Revision(revisions[1]),
            RecordKey::Decision(src.decision.id()),
            release_key(&src.release),
        ]
    );
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn inventory_makes_listed_names_durable() {
    let mut src = source();
    let before = src.store.backend_mut().syncs;
    src.store.inventory().unwrap();
    assert!(src.store.backend_mut().syncs > before);
}

#[test]
fn inventory_and_export_fail_closed_on_damage() {
    let mut src = source();
    let name = format!("tree-{}", src.base.tree_id());
    let good = src.store.backend_mut().files[&name].clone();
    let tampered = edit(&good, "a\\n", "z\\n");
    src.store.backend_mut().files.insert(name.clone(), tampered);
    let before = src.store.backend_mut().syncs;
    assert!(matches!(src.store.inventory(), Err(Error::Record { .. })));
    // A failed inventory reports nothing, so it needs no barrier.
    assert_eq!(src.store.backend_mut().syncs, before);
    assert!(
        src.store
            .export_record(RecordKey::Tree(src.base.tree_id()))
            .is_err()
    );
    // Dependants fail too.
    assert!(src.store.export_record(release_key(&src.release)).is_err());

    // A valid JSON encoding with the files in reverse order replays
    // locally but must never be treated as byte-identical on a retry.
    let mut reversed = src.base.to_record();
    reversed.files.reverse();
    src.store
        .backend_mut()
        .files
        .insert(name.clone(), serde_json::to_vec(&reversed).unwrap());
    assert_eq!(src.store.snapshot(src.base.tree_id()).unwrap(), src.base);
    assert!(matches!(
        src.store.inventory(),
        Err(Error::Inconsistent { .. })
    ));

    // A valid but differently spelled record cannot be exported.
    let spaced = String::from_utf8(good).unwrap().replacen(':', ": ", 1);
    src.store
        .backend_mut()
        .files
        .insert(name, spaced.into_bytes());
    assert!(matches!(
        src.store.inventory(),
        Err(Error::Inconsistent { .. })
    ));
    assert!(matches!(
        src.store.export_record(RecordKey::Tree(src.base.tree_id())),
        Err(Error::Inconsistent { .. })
    ));

    src.store
        .backend_mut()
        .files
        .insert("stray".to_string(), Vec::new());
    assert!(matches!(
        src.store.inventory(),
        Err(Error::UnexpectedKey { .. })
    ));
}

#[test]
fn export_rejects_absent_records_and_other_evidence() {
    let src = source();
    let other = Snapshot::new([("c.txt", "c\n")]);
    assert!(matches!(
        src.store.export_record(RecordKey::Tree(other.tree_id())),
        Err(Error::Missing { .. })
    ));
    let wrong = RecordKey::Release {
        candidate: src.release.candidate,
        evidence: litze::EvidenceId::from_bytes([7; 32]),
    };
    assert!(matches!(
        src.store.export_record(wrong),
        Err(Error::ReleaseConflict { .. })
    ));
}

#[test]
fn replication_reproduces_the_store_byte_for_byte() -> TestResult {
    let mut src = source();
    let mut dst = Store::new(Memory::default());
    let keys = copy_all(&mut src.store, &mut dst);
    assert_eq!(dst.inventory()?, keys);
    assert_eq!(dst.backend_mut().files, src.store.backend_mut().files);
    assert_eq!(dst.release(src.release.candidate)?, src.release);
    let (_, tree) = dst.restore(src.release.candidate)?;
    assert_eq!(tree.tree_id(), src.release.tree);
    assert_eq!(dst.rebuild()?, src.store.rebuild()?);
    Ok(())
}

#[test]
fn repeated_import_changes_nothing_but_confirms_durability() {
    let mut src = source();
    let mut dst = Store::new(Memory::default());
    let keys = copy_all(&mut src.store, &mut dst);
    let files = dst.backend_mut().files.clone();
    let installs = dst.backend_mut().installs;
    for &key in &keys {
        let bytes = src.store.export_record(key).unwrap();
        let before = dst.backend_mut().syncs;
        dst.import_record(key, &bytes).unwrap();
        assert!(
            dst.backend_mut().syncs > before,
            "{key:?} acknowledged without a barrier"
        );
    }
    assert_eq!(dst.backend_mut().files, files);
    assert_eq!(dst.backend_mut().installs, installs);
}

#[test]
fn ambiguous_install_is_completed_by_a_retry() {
    let mut src = source();
    let keys = src.store.inventory().unwrap();
    let mut dst = Store::new(Memory::default());
    for &key in &keys {
        let bytes = src.store.export_record(key).unwrap();
        dst.backend_mut().fail_next_sync_after_install = true;
        assert!(matches!(dst.import_record(key, &bytes), Err(Error::Io(_))));
        // The record is visible but was never acknowledged.
        assert!(dst.backend_mut().installed_since_sync);
        dst.import_record(key, &bytes).unwrap();
        assert!(!dst.backend_mut().installed_since_sync);
    }
    assert_eq!(dst.inventory().unwrap(), keys);
}

#[test]
fn dependencies_must_arrive_first() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let left = RecordKey::Revision(src.left.revision_id());
    let decision = RecordKey::Decision(src.decision.id());
    let export = |key| src.store.export_record(key).unwrap();

    let mut dst = Store::new(Memory::default());
    assert!(matches!(
        rejects(&mut dst, left, &export(left)),
        Error::Missing { .. }
    ));
    assert!(matches!(
        rejects(&mut dst, decision, &export(decision)),
        Error::Missing { .. }
    ));
    dst.import_record(tree, &export(tree)).unwrap();
    // The decision's participants are still absent.
    assert!(matches!(
        rejects(&mut dst, decision, &export(decision)),
        Error::Missing { .. }
    ));
    dst.import_record(left, &export(left)).unwrap();
    assert!(matches!(
        rejects(&mut dst, decision, &export(decision)),
        Error::Missing { .. }
    ));
}

#[test]
fn release_needs_every_input() {
    let mut src = source();
    let keys = src.store.inventory().unwrap();
    let release = release_key(&src.release);
    let bytes = src.store.export_record(release).unwrap();
    for &skipped in keys.iter().filter(|&&key| key != release) {
        let mut dst = Store::new(Memory::default());
        for &key in keys.iter().filter(|&&key| key != release && key != skipped) {
            let record = src.store.export_record(key).unwrap();
            let _ = dst.import_record(key, &record);
        }
        let before = dst.backend_mut().files.clone();
        assert!(
            dst.import_record(release, &bytes).is_err(),
            "release installed without {skipped:?}"
        );
        assert_eq!(dst.backend_mut().files, before);
    }
}

#[test]
fn revision_import_decodes_its_base_once() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let left = RecordKey::Revision(src.left.revision_id());
    let export = |key| src.store.export_record(key).unwrap();

    let mut dst = Store::new(Memory::default());
    dst.import_record(tree, &export(tree)).unwrap();
    let base_name = dst.backend_mut().name("tree-");
    dst.backend_mut().reads.borrow_mut().clear();

    // Validation loads the base once; installing must not load it again.
    dst.import_record(left, &export(left)).unwrap();
    assert_eq!(dst.backend_mut().take_reads(&base_name), 1);

    // An idempotent retry validates afresh and still reads the base once.
    let files = dst.backend_mut().files.clone();
    let installs = dst.backend_mut().installs;
    let syncs = dst.backend_mut().syncs;
    dst.import_record(left, &export(left)).unwrap();
    assert_eq!(dst.backend_mut().take_reads(&base_name), 1);
    assert!(dst.backend_mut().syncs > syncs, "retry without a barrier");
    assert_eq!(dst.backend_mut().files, files);
    assert_eq!(dst.backend_mut().installs, installs);
    assert_eq!(dst.revision(src.left.revision_id()).unwrap(), src.left);
}

#[test]
fn ambiguous_revision_install_retries_without_rereading_the_base() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let left = RecordKey::Revision(src.left.revision_id());
    let bytes = src.store.export_record(left).unwrap();

    let mut dst = Store::new(Memory::default());
    dst.import_record(tree, &src.store.export_record(tree).unwrap())
        .unwrap();
    let base_name = dst.backend_mut().name("tree-");
    dst.backend_mut().reads.borrow_mut().clear();

    dst.backend_mut().fail_next_sync_after_install = true;
    assert!(matches!(dst.import_record(left, &bytes), Err(Error::Io(_))));
    assert!(dst.backend_mut().installed_since_sync);
    assert_eq!(dst.backend_mut().take_reads(&base_name), 1);

    dst.import_record(left, &bytes).unwrap();
    assert!(!dst.backend_mut().installed_since_sync);
    assert_eq!(dst.backend_mut().take_reads(&base_name), 1);
    assert_eq!(dst.export_record(left).unwrap(), bytes);
}

/// Maps a good base and another tree's bytes to what the base name holds
/// instead.
type Damage = fn(&[u8], &[u8]) -> Vec<u8>;

#[test]
fn revision_import_refuses_a_damaged_base() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let left = RecordKey::Revision(src.left.revision_id());
    let bytes = src.store.export_record(left).unwrap();
    let mut other = Store::new(Memory::default());
    other
        .put_snapshot(&Snapshot::new([("other.txt", "other\n")]))
        .unwrap();
    let misfiled = other.backend_mut().files.values().next().unwrap().clone();

    let damages: [Damage; 2] = [
        |good, _| good[..good.len() / 2].to_vec(),
        |_, misfiled| misfiled.to_vec(),
    ];
    for damage in damages {
        let mut dst = Store::new(Memory::default());
        let good = src.store.export_record(tree).unwrap();
        dst.import_record(tree, &good).unwrap();
        let base_name = dst.backend_mut().name("tree-");
        dst.backend_mut()
            .files
            .insert(base_name, damage(&good, &misfiled));
        let err = rejects(&mut dst, left, &bytes);
        assert!(
            matches!(err, Error::Malformed { .. } | Error::WrongId { .. }),
            "{err}"
        );
    }
}

#[test]
fn snapshot_import_refuses_to_confirm_a_damaged_record() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let good = src.store.export_record(tree).unwrap();
    let mut dst = Store::new(Memory::default());
    dst.import_record(tree, &good).unwrap();
    let base_name = dst.backend_mut().name("tree-");
    dst.backend_mut()
        .files
        .insert(base_name, good[..good.len() / 2].to_vec());
    assert!(matches!(
        rejects(&mut dst, tree, &good),
        Error::Malformed { .. }
    ));
}

#[test]
fn revision_import_refuses_to_confirm_a_damaged_record() {
    let src = source();
    let tree = RecordKey::Tree(src.base.tree_id());
    let left = RecordKey::Revision(src.left.revision_id());
    let good = src.store.export_record(left).unwrap();
    let mut dst = Store::new(Memory::default());
    dst.import_record(tree, &src.store.export_record(tree).unwrap())
        .unwrap();
    dst.import_record(left, &good).unwrap();
    let name = dst.backend_mut().name("revision-");
    dst.backend_mut()
        .files
        .insert(name, good[..good.len() / 2].to_vec());
    assert!(matches!(
        rejects(&mut dst, left, &good),
        Error::Malformed { .. }
    ));
}

/// A destination holding every input but not the release.
fn inputs_only(src: &mut Source) -> Store<Memory> {
    let mut dst = Store::new(Memory::default());
    let release = release_key(&src.release);
    for key in src.store.inventory().unwrap() {
        if key != release {
            let bytes = src.store.export_record(key).unwrap();
            dst.import_record(key, &bytes).unwrap();
        }
    }
    dst
}

fn rejects(dst: &mut Store<Memory>, key: RecordKey, bytes: &[u8]) -> Error {
    let before = dst.backend_mut().files.clone();
    let installs = dst.backend_mut().installs;
    let err = dst.import_record(key, bytes).unwrap_err();
    assert_eq!(dst.backend_mut().files, before, "{err}");
    assert_eq!(dst.backend_mut().installs, installs, "{err}");
    err
}

#[test]
fn corrupt_or_misfiled_records_are_rejected_before_install() {
    let src = source();
    let mut dst = Store::new(Memory::default());
    let tree = RecordKey::Tree(src.base.tree_id());
    let good = src.store.export_record(tree).unwrap();

    assert!(matches!(
        rejects(&mut dst, tree, b"{not json"),
        Error::Malformed { .. }
    ));
    assert!(matches!(
        rejects(&mut dst, tree, &edit(&good, "a\\n", "z\\n")),
        Error::Record { .. }
    ));
    let other = Snapshot::new([("c.txt", "c\n")]);
    assert!(matches!(
        rejects(&mut dst, RecordKey::Tree(other.tree_id()), &good),
        Error::WrongId { .. }
    ));
    // A valid record in another spelling would break exact retries.
    let spaced = String::from_utf8(good.clone())
        .unwrap()
        .replacen(':', ": ", 1);
    assert!(matches!(
        rejects(&mut dst, tree, spaced.as_bytes()),
        Error::Malformed { .. }
    ));
    let mut trailing = good.clone();
    trailing.push(b'\n');
    assert!(matches!(
        rejects(&mut dst, tree, &trailing),
        Error::Malformed { .. }
    ));
    dst.import_record(tree, &good).unwrap();

    // Bytes of one kind under a key of another.
    let revision = RecordKey::Revision(src.left.revision_id());
    let revision_bytes = src.store.export_record(revision).unwrap();
    assert!(matches!(
        rejects(&mut dst, tree, &revision_bytes),
        Error::Malformed { .. }
    ));
    assert!(matches!(
        rejects(
            &mut dst,
            RecordKey::Revision(src.right.revision_id()),
            &revision_bytes
        ),
        Error::WrongId { .. }
    ));
    assert!(matches!(
        rejects(
            &mut dst,
            revision,
            &edit(&revision_bytes, "left\\n", "lift\\n")
        ),
        Error::Record { .. }
    ));
    dst.import_record(revision, &revision_bytes).unwrap();
    let right = RecordKey::Revision(src.right.revision_id());
    let right_bytes = src.store.export_record(right).unwrap();
    dst.import_record(right, &right_bytes).unwrap();

    let decision = RecordKey::Decision(src.decision.id());
    let decision_bytes = src.store.export_record(decision).unwrap();
    assert!(matches!(
        rejects(
            &mut dst,
            decision,
            &edit(&decision_bytes, "\"left\"", "\"right\"")
        ),
        Error::Record { .. } | Error::Inconsistent { .. } | Error::WrongId { .. }
    ));
    assert!(matches!(
        rejects(
            &mut dst,
            RecordKey::Decision(litze::DecisionId::from_bytes([9; 32])),
            &decision_bytes
        ),
        Error::WrongId { .. }
    ));
    dst.import_record(decision, &decision_bytes).unwrap();
}

#[test]
fn release_manifests_are_recomposed_and_checked() {
    let mut src = source();
    let mut dst = inputs_only(&mut src);
    let key = release_key(&src.release);
    let good = src.store.export_record(key).unwrap();
    let hex = |id: &dyn std::fmt::Display| id.to_string();

    // Evidence in the key must match the manifest.
    let other_evidence = RecordKey::Release {
        candidate: src.release.candidate,
        evidence: litze::EvidenceId::from_bytes([1; 32]),
    };
    assert!(matches!(
        rejects(&mut dst, other_evidence, &good),
        Error::WrongId { .. }
    ));
    let other_candidate = RecordKey::Release {
        candidate: litze::CandidateId::from_bytes([1; 32]),
        evidence: src.release.evidence,
    };
    assert!(matches!(
        rejects(&mut dst, other_candidate, &good),
        Error::WrongId { .. }
    ));

    // A recorded tree the inputs do not produce.
    let wrong_tree = edit(
        &good,
        &format!("\"tree\":\"{}\"", hex(&src.release.tree)),
        &format!("\"tree\":\"{}\"", hex(&src.base.tree_id())),
    );
    assert!(matches!(
        rejects(&mut dst, key, &wrong_tree),
        Error::Inconsistent { .. }
    ));

    // Checks that do not produce the recorded evidence.
    let fewer_checks = edit(&good, "[\"build\",\"test\"]", "[\"build\"]");
    assert!(matches!(
        rejects(&mut dst, key, &fewer_checks),
        Error::Inconsistent { .. }
    ));
    let no_checks = edit(&good, "[\"build\",\"test\"]", "[]");
    assert!(matches!(
        rejects(&mut dst, key, &no_checks),
        Error::Malformed { .. }
    ));

    // Inputs that compose to another candidate, or skip the decision.
    let no_decision = edit(
        &good,
        &format!("\"decisions\":[\"{}\"]", hex(&src.decision.id())),
        "\"decisions\":[]",
    );
    assert!(matches!(
        rejects(&mut dst, key, &no_decision),
        Error::Compose(_) | Error::CandidateMismatch { .. }
    ));
    let one_revision = edit(
        &good,
        &format!(
            ",\"{}\"]",
            hex(&src.right.revision_id().max(src.left.revision_id()))
        ),
        "]",
    );
    assert!(matches!(
        rejects(&mut dst, key, &one_revision),
        Error::Compose(_) | Error::CandidateMismatch { .. }
    ));

    // Unknown formats, unknown fields and other spellings.
    assert!(matches!(
        rejects(&mut dst, key, &edit(&good, "\"format\":1", "\"format\":2")),
        Error::Malformed { .. }
    ));
    assert!(matches!(
        rejects(&mut dst, key, &edit(&good, "{", "{\"signed\":true,")),
        Error::Malformed { .. }
    ));
    let spaced = String::from_utf8(good.clone())
        .unwrap()
        .replacen(',', ", ", 1);
    assert!(matches!(
        rejects(&mut dst, key, spaced.as_bytes()),
        Error::Malformed { .. }
    ));

    dst.import_record(key, &good).unwrap();
    assert_eq!(dst.release(src.release.candidate).unwrap(), src.release);
}

#[test]
fn competing_evidence_never_replaces_a_release() {
    let mut src = source();
    // A peer released the same candidate with other evidence.
    let mut peer = Store::new(Memory::default());
    for key in src.store.inventory().unwrap() {
        if matches!(key, RecordKey::Release { .. }) {
            continue;
        }
        let bytes = src.store.export_record(key).unwrap();
        peer.import_record(key, &bytes).unwrap();
    }
    let competing = publish(
        &mut peer,
        &src.base,
        &src.left,
        &src.right,
        &src.decision,
        &["build"],
    );
    assert_eq!(competing.candidate, src.release.candidate);
    assert_ne!(competing.evidence, src.release.evidence);
    let competing_key = release_key(&competing);
    let bytes = peer.export_record(competing_key).unwrap();

    let before = src.store.backend_mut().files.clone();
    assert!(matches!(
        src.store.import_record(competing_key, &bytes),
        Err(Error::ReleaseConflict { .. })
    ));
    assert_eq!(src.store.backend_mut().files, before);
    assert_eq!(
        src.store.release(src.release.candidate).unwrap(),
        src.release
    );
    assert!(
        src.store
            .inventory()
            .unwrap()
            .contains(&release_key(&src.release))
    );
}

/// Copies every record `to` lacks, dependencies first.
fn pull(from: &mut Store<Memory>, to: &mut Store<Memory>) -> TestResult {
    let have = to.inventory()?;
    for key in from.inventory()? {
        if !have.contains(&key) {
            let bytes = from.export_record(key)?;
            to.import_record(key, &bytes)?;
        }
    }
    Ok(())
}

#[test]
fn offline_work_on_both_sides_merges() -> TestResult {
    let mut a = source();
    let mut b = Store::new(Memory::default());
    copy_all(&mut a.store, &mut b);

    // Each side drafts offline.
    let draft_a = change(&a.base, "draft-a", "b.txt", "from a\n");
    a.store.put_revision(&draft_a)?;
    let draft_b = change(&a.base, "draft-b", "c.txt", "from b\n");
    b.put_revision(&draft_b)?;

    pull(&mut a.store, &mut b)?;
    pull(&mut b, &mut a.store)?;
    let left = a.store.inventory()?;
    assert_eq!(left, b.inventory()?);
    assert!(left.contains(&RecordKey::Revision(draft_a.revision_id())));
    assert!(left.contains(&RecordKey::Revision(draft_b.revision_id())));
    assert_eq!(a.store.backend_mut().files, b.backend_mut().files);
    Ok(())
}

#[test]
fn record_keys_round_trip_through_serde() -> TestResult {
    let src = source();
    let keys = [
        RecordKey::Tree(src.base.tree_id()),
        RecordKey::Revision(src.left.revision_id()),
        RecordKey::Decision(src.decision.id()),
        release_key(&src.release),
    ];
    for key in keys {
        let text = serde_json::to_string(&key)?;
        assert_eq!(serde_json::from_str::<RecordKey>(&text)?, key);
    }
    let release = serde_json::to_value(release_key(&src.release))?;
    let mut extra = release.clone();
    extra["Release"]["signed"] = serde_json::Value::Bool(true);
    assert!(serde_json::from_value::<RecordKey>(extra).is_err());
    Ok(())
}

/// A fresh, empty directory under Cargo's per-target scratch space.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("litze-transfer-{name}"));
    match fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => panic!("{err}"),
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn disk_stores_replicate_and_reopen() -> TestResult {
    let mut src = source();
    let dir = fresh("replicate");
    let mut dst = Store::new(Disk::open(&dir)?);
    let keys = copy_all(&mut src.store, &mut dst);
    drop(dst);

    let mut reopened = Store::new(Disk::open(&dir)?);
    assert_eq!(reopened.inventory()?, keys);
    for &key in &keys {
        assert_eq!(reopened.export_record(key)?, src.store.export_record(key)?);
    }
    assert_eq!(reopened.release(src.release.candidate)?, src.release);
    // Only records, no stages left behind.
    let mut names: Vec<String> = fs::read_dir(&dir)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()?;
    names.sort();
    let mut expected: Vec<String> = src.store.backend_mut().files.keys().cloned().collect();
    expected.sort();
    assert_eq!(names, expected);
    Ok(())
}
