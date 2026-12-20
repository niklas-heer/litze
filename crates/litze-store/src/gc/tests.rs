//! Collection and pins on a real directory, including failures and process
//! exits at every sweep boundary.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use litze::{BlobId, Change, Check, ComposeError, RevisionId, Snapshot, compose};

use super::{Boundary, Collection, collect, collect_with};
use crate::store::revision_key;
use crate::{Backend, Disk, Error, Store};

const EXIT_CODE: i32 = 87;
const EXIT_DIR: &str = "LITZE_GC_EXIT_DIR";
const EXIT_AT: &str = "LITZE_GC_EXIT_AT";
const EXIT_CANDIDATES: &str = "LITZE_GC_EXIT_CANDIDATES";

/// Keep concurrent invocations of the same test binary independent.
fn scratch(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe
        .parent()
        .unwrap()
        .join(format!("litze-store-gc-{}-{name}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

/// Every entry's name and bytes, hidden pins and stages included.
fn listing(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn owner(fill: u8) -> BlobId {
    BlobId::from_bytes([fill; 32])
}

/// A store with two decision participants, one released revision, one
/// pinned draft and two unreferenced drafts.
struct Fixture {
    dir: PathBuf,
    /// Participants of the decision.
    a: RevisionId,
    b: RevisionId,
    /// Composed by the release.
    released: RevisionId,
    /// Pinned by owner 1.
    pinned: RevisionId,
    /// Unreferenced drafts, sorted.
    drafts: [RevisionId; 2],
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = scratch(name);
        let base = Snapshot::new([("retry", "attempts = 2"), ("notes", "none")]);
        let edit = |agent: &str, path: &str, text: &str| -> Change {
            let mut workspace = base.fork(agent);
            workspace.write(path, text);
            workspace.change()
        };
        let a = edit("agent-a", "retry", "attempts = 3");
        let b = edit("agent-b", "retry", "attempts = 5");
        let released = edit("agent-c", "notes", "released");
        let pinned = edit("agent-d", "notes", "pinned");
        let first = edit("agent-e", "notes", "draft one");
        let second = edit("agent-f", "notes", "draft two");
        let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &[a.clone(), b.clone()])
        else {
            panic!("the edits must conflict");
        };
        let choice = conflicts[0].choose("agent-b").unwrap();

        let mut store = Store::new(Disk::open(&dir).unwrap());
        let tree = store.put_snapshot(&base).unwrap();
        for change in [&a, &b, &released, &pinned, &first, &second] {
            store.put_revision(change).unwrap();
        }
        store.put_decision(&choice).unwrap();
        let candidate = compose(&base, std::slice::from_ref(&released)).unwrap();
        let check = Check::new("ok", |_| Ok(()));
        let checked = candidate.check(&[&check]);
        store
            .publish(&checked, tree, &[released.revision_id()], &[])
            .unwrap();
        store.pin_revision(owner(1), pinned.revision_id()).unwrap();

        let mut drafts = [first.revision_id(), second.revision_id()];
        drafts.sort_unstable();
        Self {
            dir,
            a: a.revision_id(),
            b: b.revision_id(),
            released: released.revision_id(),
            pinned: pinned.revision_id(),
            drafts,
        }
    }

    /// Every revision, so collection has to tell them apart.
    fn candidates(&self) -> Vec<RevisionId> {
        vec![
            self.drafts[1],
            self.a,
            self.b,
            self.released,
            self.pinned,
            self.drafts[0],
            self.drafts[1],
        ]
    }

    fn protected(&self) -> Vec<RevisionId> {
        let mut protected = vec![self.a, self.b, self.released, self.pinned];
        protected.sort_unstable();
        protected
    }

    fn draft_bytes(&self) -> u64 {
        self.drafts
            .iter()
            .map(|&id| fs::metadata(self.dir.join(revision_key(id))).unwrap().len())
            .sum()
    }

    /// The listing after a complete sweep.
    fn swept(&self, before: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
        let mut after = before.clone();
        for &id in &self.drafts {
            assert!(after.remove(&revision_key(id)).is_some());
        }
        after
    }

    /// Retries the sweep and checks the final state.
    fn finish(&self, before: &BTreeMap<String, Vec<u8>>) {
        let retry = collect(&self.dir, &self.candidates(), true).unwrap();
        assert!(retry.eligible.iter().all(|id| self.drafts.contains(id)));
        let mut seen: Vec<RevisionId> = retry
            .eligible
            .iter()
            .chain(&retry.absent)
            .copied()
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, self.drafts);
        assert_eq!(retry.protected, self.protected());
        assert_eq!(listing(&self.dir), self.swept(before));
        let store = Store::new(Disk::open(&self.dir).unwrap());
        let index = store.rebuild().unwrap();
        assert!(self.drafts.iter().all(|id| !index.revisions.contains(id)));
        assert_eq!(store.pinned_revisions(owner(1)).unwrap(), [self.pinned]);
    }
}

#[test]
fn preview_classifies_without_changes() {
    let fixture = Fixture::new("preview");
    let before = listing(&fixture.dir);
    let missing = RevisionId::from_bytes([7; 32]);
    let mut candidates = fixture.candidates();
    candidates.push(missing);
    let collection = collect(&fixture.dir, &candidates, false).unwrap();
    assert_eq!(
        collection,
        Collection {
            eligible: fixture.drafts.to_vec(),
            protected: fixture.protected(),
            absent: vec![missing],
            bytes: fixture.draft_bytes(),
        }
    );
    assert!(collection.bytes > 0);
    assert_eq!(listing(&fixture.dir), before);
    // Unrequested drafts are never touched, even when applying.
    let none = collect(&fixture.dir, &[missing], true).unwrap();
    assert_eq!(none.absent, [missing]);
    assert!(none.eligible.is_empty() && none.protected.is_empty());
    assert_eq!(none.bytes, 0);
    assert_eq!(listing(&fixture.dir), before);
}

#[test]
fn apply_removes_only_eligible_and_retries_cleanly() {
    let fixture = Fixture::new("apply");
    let before = listing(&fixture.dir);
    let bytes = fixture.draft_bytes();
    let applied = collect(&fixture.dir, &fixture.candidates(), true).unwrap();
    assert_eq!(applied.eligible, fixture.drafts);
    assert_eq!(applied.protected, fixture.protected());
    assert_eq!(applied.bytes, bytes);
    assert_eq!(listing(&fixture.dir), fixture.swept(&before));

    let retry = collect(&fixture.dir, &fixture.candidates(), true).unwrap();
    assert_eq!(retry.eligible, []);
    assert_eq!(retry.absent, fixture.drafts);
    assert_eq!(retry.bytes, 0);
    fixture.finish(&before);
}

#[test]
fn pins_are_durable_idempotent_and_local() {
    let fixture = Fixture::new("pins");
    let draft = fixture.drafts[0];
    let mut store = Store::new(Disk::open(&fixture.dir).unwrap());
    let keys = store.backend().keys().unwrap();
    let inventory = store.inventory().unwrap();

    store.pin_revision(owner(2), draft).unwrap();
    store.pin_revision(owner(2), draft).unwrap();
    store.pin_revision(owner(3), draft).unwrap();
    assert_eq!(store.pinned_revisions(owner(2)).unwrap(), [draft]);
    assert_eq!(store.pinned_revisions(owner(3)).unwrap(), [draft]);
    assert_eq!(store.pinned_revisions(owner(1)).unwrap(), [fixture.pinned]);
    assert_eq!(store.pinned_revisions(owner(4)).unwrap(), []);
    // Pins never appear as records, so replication ignores them.
    assert_eq!(store.backend().keys().unwrap(), keys);
    assert_eq!(store.inventory().unwrap(), inventory);
    assert!(matches!(
        store.pin_revision(owner(2), RevisionId::from_bytes([7; 32])),
        Err(Error::Missing { .. })
    ));
    drop(store);

    // A pin outlives every handle; any owner retains the revision.
    let protected = |dir: &Path| collect(dir, &[draft], false).unwrap().protected;
    assert_eq!(protected(&fixture.dir), [draft]);
    let mut store = Store::new(Disk::open(&fixture.dir).unwrap());
    store.unpin_revision(owner(2), draft).unwrap();
    store.unpin_revision(owner(2), draft).unwrap();
    drop(store);
    assert_eq!(protected(&fixture.dir), [draft]);
    let mut store = Store::new(Disk::open(&fixture.dir).unwrap());
    store.unpin_revision(owner(3), draft).unwrap();
    drop(store);
    let collection = collect(&fixture.dir, &[draft], true).unwrap();
    assert_eq!(collection.eligible, [draft]);

    // Pinning a removed revision fails; unpinning it is still a no-op.
    let mut store = Store::new(Disk::open(&fixture.dir).unwrap());
    assert!(matches!(
        store.pin_revision(owner(2), draft),
        Err(Error::Missing { .. })
    ));
    store.unpin_revision(owner(2), draft).unwrap();
}

#[test]
fn locks_exclude_collection_and_handles() {
    let fixture = Fixture::new("locks");
    let would_block = |result: Result<Collection, Error>| matches!(result, Err(Error::Io(err)) if err.kind() == ErrorKind::WouldBlock);
    let first = Disk::open(&fixture.dir).unwrap();
    let second = Disk::open(&fixture.dir).unwrap();
    assert!(would_block(collect(&fixture.dir, &fixture.drafts, true)));
    drop(first);
    assert!(would_block(collect(&fixture.dir, &fixture.drafts, false)));
    drop(second);
    assert!(collect(&fixture.dir, &fixture.drafts, false).is_ok());

    let exclusive = Disk::open_exclusive(&fixture.dir).unwrap();
    let err = Disk::open(&fixture.dir).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    assert!(would_block(collect(&fixture.dir, &fixture.drafts, false)));
    drop(exclusive);
    assert!(Disk::open(&fixture.dir).is_ok());
}

#[test]
fn removal_needs_the_exclusive_lock() {
    let fixture = Fixture::new("shared-remove");
    let mut disk = Disk::open(&fixture.dir).unwrap();
    let err = disk
        .remove_record(&revision_key(fixture.drafts[0]))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    assert!(fixture.dir.join(revision_key(fixture.drafts[0])).exists());
}

#[test]
fn damaged_pins_fail_closed_before_removal() {
    type Damage = fn(&Fixture);
    let cases: [(&str, Damage); 6] = [
        ("copy", |f| {
            fs::copy(
                f.dir.join(revision_key(f.drafts[0])),
                f.dir
                    .join(format!(".litze-pin-{}-{}", owner(5), f.drafts[0])),
            )
            .unwrap();
        }),
        ("other-inode", |f| {
            fs::hard_link(
                f.dir.join(revision_key(f.a)),
                f.dir
                    .join(format!(".litze-pin-{}-{}", owner(5), f.drafts[0])),
            )
            .unwrap();
        }),
        ("missing-target", |f| {
            fs::hard_link(
                f.dir.join(revision_key(f.a)),
                f.dir
                    .join(format!(".litze-pin-{}-{}", owner(5), "7".repeat(64))),
            )
            .unwrap();
        }),
        ("symlink", |f| {
            symlink(
                revision_key(f.drafts[0]),
                f.dir
                    .join(format!(".litze-pin-{}-{}", owner(5), f.drafts[0])),
            )
            .unwrap();
        }),
        ("malformed", |f| {
            fs::write(f.dir.join(".litze-pin-zz"), b"").unwrap();
        }),
        ("uppercase", |f| {
            let name = format!(".litze-pin-{}-{}", owner(5), f.drafts[0]).to_uppercase();
            let name = name.replacen(".LITZE-PIN-", ".litze-pin-", 1);
            fs::hard_link(f.dir.join(revision_key(f.drafts[0])), f.dir.join(name)).unwrap();
        }),
    ];
    for (name, damage) in cases {
        let fixture = Fixture::new(&format!("damaged-{name}"));
        damage(&fixture);
        let before = listing_names(&fixture.dir);
        let result = collect(&fixture.dir, &fixture.candidates(), true);
        assert!(result.is_err(), "{name}: {result:?}");
        assert_eq!(listing_names(&fixture.dir), before, "{name}");
        assert!(
            Store::new(Disk::open(&fixture.dir).unwrap())
                .pinned_revisions(owner(1))
                .is_err(),
            "{name}"
        );
    }
}

/// Names only, for directories holding symbolic links.
fn listing_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn unpin_refuses_a_foreign_file() {
    let fixture = Fixture::new("foreign-unpin");
    let draft = fixture.drafts[0];
    let name = format!(".litze-pin-{}-{draft}", owner(5));
    fs::copy(
        fixture.dir.join(revision_key(draft)),
        fixture.dir.join(&name),
    )
    .unwrap();
    let mut store = Store::new(Disk::open(&fixture.dir).unwrap());
    assert!(matches!(
        store.unpin_revision(owner(5), draft),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        store.pin_revision(owner(5), draft),
        Err(Error::Io(_))
    ));
    assert!(fixture.dir.join(&name).exists());
}

#[test]
fn invalid_records_fail_before_removal() {
    let fixture = Fixture::new("invalid-record");
    // A revision filed under another identity.
    fs::copy(
        fixture.dir.join(revision_key(fixture.a)),
        fixture
            .dir
            .join(revision_key(RevisionId::from_bytes([9; 32]))),
    )
    .unwrap();
    let before = listing(&fixture.dir);
    assert!(matches!(
        collect(&fixture.dir, &fixture.candidates(), true),
        Err(Error::WrongId { .. })
    ));
    assert_eq!(listing(&fixture.dir), before);

    // Whitespace alone leaves a readable local record. Collection still
    // refuses a noncanonical store, even for an unrelated deletion.
    let fixture = Fixture::new("noncanonical");
    let path = fixture.dir.join(revision_key(fixture.pinned));
    let mut bytes = fs::read(&path).unwrap();
    bytes.push(b'\n');
    fs::write(&path, bytes).unwrap();
    Store::new(Disk::open(&fixture.dir).unwrap())
        .rebuild()
        .unwrap();
    let before = listing(&fixture.dir);
    assert!(matches!(
        collect(&fixture.dir, &fixture.candidates(), true),
        Err(Error::Inconsistent { .. })
    ));
    assert_eq!(listing(&fixture.dir), before);

    let fixture = Fixture::new("unknown-name");
    fs::write(fixture.dir.join("notes.txt"), b"").unwrap();
    let before = listing(&fixture.dir);
    assert!(matches!(
        collect(&fixture.dir, &fixture.candidates(), true),
        Err(Error::UnexpectedKey { .. })
    ));
    assert_eq!(listing(&fixture.dir), before);
}

/// The sweep boundaries for two eligible revisions, in order.
const BOUNDARIES: [Boundary; 3] = [Boundary::Synced, Boundary::Removed(0), Boundary::Removed(1)];

#[test]
fn every_failed_sweep_boundary_recovers() {
    for (at, &stop) in BOUNDARIES.iter().enumerate() {
        let fixture = Fixture::new(&format!("fail-{at}"));
        let before = listing(&fixture.dir);
        let result = collect_with(&fixture.dir, &fixture.candidates(), true, &mut |reached| {
            if reached == stop {
                Err(std::io::Error::other("injected"))
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(Error::Io(_))), "{at}: {result:?}");
        fixture.finish(&before);
    }
}

/// Runs only inside a child started by `process_exit_mid_sweep_then_retry`.
#[test]
fn exit_child() {
    let (Ok(dir), Ok(at)) = (std::env::var(EXIT_DIR), std::env::var(EXIT_AT)) else {
        return;
    };
    let stop = BOUNDARIES[at.parse::<usize>().unwrap()];
    let candidates: Vec<RevisionId> = std::env::var(EXIT_CANDIDATES)
        .unwrap()
        .split(',')
        .map(|id| id.parse().unwrap())
        .collect();
    let _ = collect_with(Path::new(&dir), &candidates, true, &mut |reached| {
        if reached == stop {
            std::process::exit(EXIT_CODE);
        }
        Ok(())
    });
    panic!("the sweep never reached {stop:?}");
}

#[test]
fn process_exit_mid_sweep_then_retry() {
    let exe = std::env::current_exe().unwrap();
    for at in 0..BOUNDARIES.len() {
        let fixture = Fixture::new(&format!("exit-{at}"));
        let before = listing(&fixture.dir);
        let output = Command::new(&exe)
            .args(["--exact", "gc::tests::exit_child", "--nocapture"])
            .arg("--test-threads=1")
            .env(EXIT_DIR, &fixture.dir)
            .env(EXIT_AT, at.to_string())
            .env(
                EXIT_CANDIDATES,
                fixture
                    .candidates()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(EXIT_CODE),
            "{at}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The exited process released its lock.
        fixture.finish(&before);
    }
}

#[test]
fn shared_listing_tolerates_unpin_between_scan_and_validation() {
    let f = Fixture::new("unpin-race");
    let reader = Store::new(Disk::open(&f.dir).unwrap());
    let mut writer = Store::new(Disk::open(&f.dir).unwrap());
    writer.pin_revision(owner(2), f.drafts[0]).unwrap();
    let names = reader.backend().pin_names().unwrap();
    assert_eq!(names.len(), 2);

    writer.unpin_revision(owner(2), f.drafts[0]).unwrap();
    assert_eq!(
        reader.validate_pins(names.clone()).unwrap(),
        [(owner(1), f.pinned)]
    );
    drop(reader);
    drop(writer);

    // An exclusive scan cannot race another cooperating writer.
    let collector = Store::new(Disk::open_exclusive(&f.dir).unwrap());
    assert!(matches!(
        collector.validate_pins(names),
        Err(Error::Inconsistent { .. })
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn malformed_pin_bytes_stop_both_listing_and_collection() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new("pin-utf8");
    fs::write(f.dir.join(OsStr::from_bytes(b".litze-pin-\xff")), []).unwrap();
    let store = Store::new(Disk::open(&f.dir).unwrap());
    assert!(
        matches!(store.pinned_revisions(owner(1)), Err(Error::Io(e)) if e.kind() == ErrorKind::InvalidData)
    );
    drop(store);
    assert!(collect(&f.dir, &f.drafts, true).is_err());
    assert!(
        f.drafts
            .iter()
            .all(|id| f.dir.join(revision_key(*id)).exists())
    );
}
