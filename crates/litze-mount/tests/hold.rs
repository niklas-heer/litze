//! Workspaces hold their revisions against garbage collection, across
//! processes, restarts and the real command line.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{
    fs,
    io::ErrorKind,
    path::PathBuf,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use litze::{RevisionId, Snapshot};
use litze_mount::{Cache, Workspace};
use litze_store::{Collection, Disk, Store};
use serde::Deserialize;

const BIN: &str = env!("CARGO_BIN_EXE_litze-mount");

/// A project with one store, origin and cache, and two pinned workspaces.
struct Project {
    root: PathBuf,
    tree: String,
}

impl Project {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("hold-{name}-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for dir in ["store", "origin", "cache", "alice", "bob", "src"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(root.join("src/key"), "original").unwrap();
        let mut project = Self {
            root,
            tree: String::new(),
        };
        project.tree = project
            .ok(&["import", "store", "origin", "src/key"])
            .trim()
            .to_string();
        for agent in ["alice", "bob"] {
            let pinned = project.ok(&["pin", agent, "cache", "origin", &project.tree]);
            assert_eq!(pinned, format!("Pinned {}\n", project.tree));
        }
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn call(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.call(args);
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let output = self.call(args);
        assert!(!output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    /// Opens a workspace in this process, offline.
    fn workspace(&self, agent: &str) -> Workspace {
        Workspace::open(
            &self.path(agent),
            Cache::open(&self.path("cache")).unwrap(),
            None,
        )
        .unwrap()
    }

    /// Writes one private edit through the library, then closes it.
    fn edit(&self, agent: &str, bytes: &str) {
        self.workspace(agent)
            .write("src/key", bytes.as_bytes())
            .unwrap();
    }

    fn held(&self, agent: &str) -> Vec<String> {
        self.ok(&["held", agent, "cache", "store"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn gc(&self, apply: bool, revisions: &[&str]) -> Report {
        let mut args = vec!["gc", "store"];
        if apply {
            args.push("--apply");
        }
        args.extend(revisions);
        let out = self.ok(&args);
        // One JSON line, fields in the documented order.
        let keys = ["applied", "eligible", "protected", "absent", "bytes"]
            .map(|key| out.find(&format!("\"{key}\":")).unwrap());
        assert!(keys.is_sorted(), "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        let report: Report = serde_json::from_str(&out).unwrap();
        assert_eq!(report.applied, apply);
        report
    }

    fn stored(&self, revision: &str) -> bool {
        let store = Store::new(Disk::open(self.path("store")).unwrap());
        match store.revision(revision.parse().unwrap()) {
            Ok(_) => true,
            Err(litze_store::Error::Missing { .. }) => false,
            Err(error) => panic!("{error}"),
        }
    }
}

/// The JSON report of `gc`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    applied: bool,
    eligible: Vec<String>,
    protected: Vec<String>,
    absent: Vec<String>,
    bytes: u64,
}

fn sorted(mut ids: Vec<&str>) -> Vec<&str> {
    ids.sort_unstable();
    ids
}

#[test]
fn cli_holds_checkpoints_until_released_then_collects_them() {
    let p = Project::new("cli");
    p.edit("alice", "one");
    let first = p.ok(&["checkpoint", "alice", "cache", "store", "draft"]);
    let first = first.trim();
    assert_eq!(p.held("alice"), [first]);
    assert!(p.held("bob").is_empty(), "holds belong to one owner");

    p.edit("alice", "two");
    let second = p.ok(&["checkpoint", "alice", "cache", "store", "draft"]);
    let second = second.trim();
    assert_ne!(first, second);
    // Checkpointing the same edits again reuses the revision and its hold.
    assert_eq!(
        p.ok(&["checkpoint", "alice", "cache", "store", "draft"])
            .trim(),
        second
    );
    assert_eq!(p.held("alice"), sorted(vec![first, second]));

    // Bob holds Alice's older draft on the same pinned tree.
    p.ok(&["hold", "bob", "cache", "store", first]);
    p.ok(&["hold", "bob", "cache", "store", first]);
    assert_eq!(p.held("bob"), [first]);

    let unknown = unknown();
    let report = p.gc(false, &[second, first, &unknown, first]);
    assert_eq!(report.eligible, [""; 0]);
    assert_eq!(report.protected, sorted(vec![first, second]));
    assert_eq!(report.absent, [unknown.as_str()]);
    assert_eq!(report.bytes, 0);

    // Alice releases her draft, but Bob still holds it.
    p.ok(&["unhold", "alice", "cache", "store", first]);
    p.ok(&["unhold", "alice", "cache", "store", first]);
    assert_eq!(p.held("alice"), [second]);
    let report = p.gc(true, &[first]);
    assert_eq!(report.protected, [first]);
    assert!(p.stored(first));

    // Once nobody holds it, a preview reports it and deletes nothing.
    p.ok(&["unhold", "bob", "cache", "store", first]);
    let preview = p.gc(false, &[first, second]);
    assert_eq!(preview.eligible, [first]);
    assert_eq!(preview.protected, [second]);
    let bytes = preview.bytes;
    assert!(bytes > 0);
    assert!(p.stored(first));

    // Applying reclaims it, and a retry finds nothing left.
    let applied = p.gc(true, &[first, second]);
    assert_eq!(applied.eligible, [first]);
    assert_eq!(applied.bytes, bytes);
    assert!(!p.stored(first));
    assert!(p.stored(second));
    let retry = p.gc(true, &[first]);
    assert_eq!(retry.absent, [first]);
    assert_eq!(retry.bytes, 0);
    assert_eq!(p.held("alice"), [second]);
    assert!(p.held("bob").is_empty(), "bob released his hold");

    // The pinned base snapshot and the held draft still load.
    let mut alice = p.workspace("alice");
    let mut store = Store::new(Disk::open(p.path("store")).unwrap());
    let change = store.revision(second.parse().unwrap()).unwrap();
    assert_eq!(change.base_tree(), alice.manifest().tree);
    assert_eq!(
        alice
            .save_checkpoint(&mut store, "draft")
            .unwrap()
            .to_string(),
        second
    );
}

#[test]
fn cli_rejects_holds_outside_the_pinned_tree_and_bad_gc_arguments() {
    let p = Project::new("reject");
    // A stored revision on another tree.
    let mut store = Store::new(Disk::open(p.path("store")).unwrap());
    let other = Snapshot::new([("src/key", "elsewhere")]);
    store.put_snapshot(&other).unwrap();
    let mut fork = other.fork("other");
    fork.write("src/key", "changed");
    let foreign = store.put_revision(&fork.change()).unwrap().to_string();
    drop(store);

    let error = p.fails(&["hold", "alice", "cache", "store", &foreign]);
    assert!(error.contains("pinned tree"), "{error}");
    p.fails(&["hold", "alice", "cache", "store", &unknown()]);
    p.fails(&["hold", "alice", "cache", "store", "not-an-id"]);
    assert!(p.held("alice").is_empty(), "rejected holds leave none");
    assert!(
        !p.path("alice").join("owner").exists(),
        "a rejected hold creates no identity"
    );

    // An identity-free workspace releases nothing, successfully.
    p.ok(&["unhold", "alice", "cache", "store", &foreign]);
    p.fails(&["gc", "store"]);
    p.fails(&["gc", "store", "--apply"]);
    p.fails(&["gc", "store", "not-an-id"]);
    p.fails(&["gc", "missing-store", &foreign]);
    // The unheld foreign revision was never touched by the failures.
    assert!(p.stored(&foreign));
}

#[test]
fn collection_runs_while_workspaces_stay_open_but_not_beside_a_store_handle() {
    let p = Project::new("open");
    let mut alice = p.workspace("alice");
    let mut bob = p.workspace("bob");
    let alice_owner = alice.owner().unwrap();
    assert_eq!(alice.owner().unwrap(), alice_owner);
    assert_ne!(alice_owner, bob.owner().unwrap(), "owners are unique");

    let base = p.path("store");
    let (old, current, shared) = {
        let mut store = Store::new(Disk::open(&base).unwrap());
        alice.write("src/key", b"old").unwrap();
        let old = alice.save_checkpoint(&mut store, "draft").unwrap();
        alice.write("src/key", b"current").unwrap();
        let current = alice.save_checkpoint(&mut store, "draft").unwrap();
        bob.write("src/key", b"shared").unwrap();
        let shared = bob.save_checkpoint(&mut store, "bob").unwrap();
        alice.hold(&mut store, shared).unwrap();
        alice.unhold(&mut store, old).unwrap();
        assert_eq!(
            alice.held(&store).unwrap(),
            sorted_ids(vec![current, shared])
        );
        assert_eq!(bob.held(&store).unwrap(), [shared]);

        // An open store handle keeps collection out, in- and out-of-process.
        let blocked = litze_store::collect(&base, &[old], true);
        assert!(
            matches!(&blocked, Err(litze_store::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock),
            "{blocked:?}"
        );
        p.fails(&["gc", "store", "--apply", &old.to_string()]);
        assert!(store.revision(old).is_ok());
        (old, current, shared)
    };

    // Both workspaces stay open: collection takes no workspace lock.
    let all = [old, current, shared];
    let preview = litze_store::collect(&base, &all, false).unwrap();
    assert_eq!(preview.eligible, [old]);
    assert_eq!(preview.protected, sorted_ids(vec![current, shared]));
    let applied = litze_store::collect(&base, &all, true).unwrap();
    assert_eq!(
        applied,
        Collection {
            eligible: vec![old],
            protected: preview.protected.clone(),
            absent: Vec::new(),
            bytes: preview.bytes,
        }
    );
    assert!(applied.bytes > 0);

    // The open workspaces still read, write and checkpoint afterwards.
    alice.write("src/key", b"later").unwrap();
    let mut store = Store::new(Disk::open(&base).unwrap());
    let later = alice.save_checkpoint(&mut store, "draft").unwrap();
    assert!(store.revision(current).is_ok());
    assert!(matches!(
        store.revision(old),
        Err(litze_store::Error::Missing { .. })
    ));
    drop(store);

    // Holds survive the workspaces, their store handles and a restart.
    drop(alice);
    drop(bob);
    let mut alice = p.workspace("alice");
    assert_eq!(alice.owner().unwrap(), alice_owner);
    let store = Store::new(Disk::open(&base).unwrap());
    assert_eq!(
        alice.held(&store).unwrap(),
        sorted_ids(vec![current, shared, later])
    );
    drop(store);
    // The command line needs the workspace lock, so close it first.
    drop(alice);
    let mut held = p.held("alice");
    held.sort_unstable();
    assert_eq!(
        held,
        sorted_ids(vec![current, shared, later])
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );

    // Bob's own hold keeps his draft after Alice releases her copy.
    let mut alice = p.workspace("alice");
    let mut store = Store::new(Disk::open(&base).unwrap());
    alice.unhold(&mut store, shared).unwrap();
    drop(store);
    let report = litze_store::collect(&base, &[shared], true).unwrap();
    assert_eq!(report.protected, [shared]);
}

#[test]
fn owner_survives_restart_and_rejects_corrupt_identity() {
    let p = Project::new("owner");
    let state = p.path("alice");
    assert!(!state.join("owner").exists(), "identity is created lazily");
    let owner = p.workspace("alice").owner().unwrap();
    let text = fs::read_to_string(state.join("owner")).unwrap();
    assert_eq!(text, format!("{owner}\n"));
    assert_eq!(p.workspace("alice").owner().unwrap(), owner);

    fs::write(state.join("owner"), owner.to_string().to_uppercase() + "\n").unwrap();
    let error = p.workspace("alice").owner().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    p.fails(&["held", "alice", "cache", "store"]);

    fs::remove_file(state.join("owner")).unwrap();
    let path = state.join("owner");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let error = p.workspace("alice").owner().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    fs::remove_file(path).unwrap();

    std::os::unix::fs::symlink(p.path("bob").join("manifest.json"), state.join("owner")).unwrap();
    let error = p.workspace("alice").owner().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
}

fn sorted_ids(mut ids: Vec<RevisionId>) -> Vec<RevisionId> {
    ids.sort_unstable();
    ids
}

/// A well-formed revision ID that no store holds.
fn unknown() -> String {
    "0".repeat(64)
}
