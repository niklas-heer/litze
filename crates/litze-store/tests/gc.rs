//! Explicit collection of obsolete drafts through the public API: holds by
//! other workspaces, decisions and releases, damaged stores, interrupted
//! sweeps, restarts and lock contention with other processes.
//!
//! Replay one model sequence with its trace:
//!
//! ```text
//! LITZE_GC_SEED=7 LITZE_GC_TRACE=1 cargo test -p litze-store --test gc seeded -- --nocapture
//! ```
//!
//! Run a larger search with `LITZE_GC_SEEDS=500 LITZE_GC_STEPS=200`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    missing_docs
)]

#[path = "gc/fixture.rs"]
mod fixture;
#[path = "gc/model.rs"]
mod model;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use litze::{Change, ComposeError, Resolution, RevisionId, Snapshot, compose, compose_with};
use litze_store::{Backend, Collection, Error, collect};

use fixture::{
    PIN_PREFIX, draft, fresh, listing, open, owner, pass, pin_name, record_len, revision_name,
    revision_path, sorted, unknown, would_block,
};

const CHILD_ROLE: &str = "LITZE_GC_ROLE";
const CHILD_DIR: &str = "LITZE_GC_DIR";
const CHILD_ARG: &str = "LITZE_GC_ARG";
const CHILD_EXIT: i32 = 86;
const NONE: [RevisionId; 0] = [];

/// Two workspaces start from one base. Workspace A saves a first draft,
/// then replaces it; workspace B is still reviewing the first draft. Two
/// further drafts were abandoned, and two others conflict and were decided.
/// A third pair was released.
struct Fixture {
    dir: PathBuf,
    base: Snapshot,
    first: Change,
    second: Change,
    abandoned: Change,
    unrequested: Change,
    left: Change,
    right: Change,
    decision: Resolution,
    shipped: Change,
    release: litze::CandidateId,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = fresh(name);
        let base = Snapshot::new([
            ("notes.md", "notes\n"),
            ("retry", "attempts = 2\n"),
            ("ship", "no\n"),
        ]);
        let first = draft(&base, "a-first", "notes.md", "draft one\n");
        let second = draft(&base, "a-second", "notes.md", "draft two\n");
        let abandoned = draft(&base, "abandoned", "notes.md", "abandoned\n");
        let unrequested = draft(&base, "unrequested", "notes.md", "never named\n");
        let left = draft(&base, "left", "retry", "attempts = 3\n");
        let right = draft(&base, "right", "retry", "attempts = 5\n");
        let shipped = draft(&base, "shipped", "ship", "yes\n");
        let Err(ComposeError::Conflicts(conflicts)) =
            compose(&base, &[left.clone(), right.clone()])
        else {
            panic!("left and right must conflict");
        };
        let decision = conflicts[0].choose("right").unwrap();

        let mut store = open(&dir);
        let tree = store.put_snapshot(&base).unwrap();
        for change in [
            &first,
            &second,
            &abandoned,
            &unrequested,
            &left,
            &right,
            &shipped,
        ] {
            store.put_revision(change).unwrap();
        }
        store.put_decision(&decision).unwrap();
        // The release covers the decision's pair too, so the release and
        // the decision both name them; `shipped` is named only by it.
        let changes = [left.clone(), right.clone(), shipped.clone()];
        let candidate = compose_with(&base, &changes, std::slice::from_ref(&decision)).unwrap();
        let check = pass();
        let checked = candidate.check(&[&check]);
        let ids = sorted(changes.iter().map(Change::revision_id));
        let release = store
            .publish(&checked, tree, &ids, &[decision.id()])
            .unwrap()
            .candidate;
        Self {
            dir,
            base,
            first,
            second,
            abandoned,
            unrequested,
            left,
            right,
            decision,
            shipped,
            release,
        }
    }

    /// A store whose released pair carries no decision, so the decision
    /// alone protects its participants.
    fn decision_only(name: &str) -> (PathBuf, Change, Change, Change) {
        let dir = fresh(name);
        let base = Snapshot::new([("retry", "attempts = 2\n")]);
        let left = draft(&base, "left", "retry", "attempts = 3\n");
        let right = draft(&base, "right", "retry", "attempts = 5\n");
        let loose = draft(&base, "loose", "retry", "attempts = 9\n");
        let Err(ComposeError::Conflicts(conflicts)) =
            compose(&base, &[left.clone(), right.clone()])
        else {
            panic!("left and right must conflict");
        };
        let mut store = open(&dir);
        store.put_snapshot(&base).unwrap();
        for change in [&left, &right, &loose] {
            store.put_revision(change).unwrap();
        }
        store
            .put_decision(&conflicts[0].choose("left").unwrap())
            .unwrap();
        (dir, left, right, loose)
    }

    fn id(change: &Change) -> RevisionId {
        change.revision_id()
    }
}

fn collection(
    eligible: &[RevisionId],
    protected: &[RevisionId],
    absent: &[RevisionId],
    bytes: u64,
) -> Collection {
    Collection {
        eligible: sorted(eligible.iter().copied()),
        protected: sorted(protected.iter().copied()),
        absent: sorted(absent.iter().copied()),
        bytes,
    }
}

#[test]
fn an_older_draft_held_by_another_workspace_survives_collection() {
    let fx = Fixture::new("scorecard");
    let (a, b) = (owner("workspace-a"), owner("workspace-b"));
    let first = Fixture::id(&fx.first);
    let second = Fixture::id(&fx.second);
    let abandoned = Fixture::id(&fx.abandoned);
    let missing = unknown(0xee);
    {
        let mut store = open(&fx.dir);
        store.pin_revision(a, second).unwrap();
        store.pin_revision(b, first).unwrap();
    }
    // Both workspaces restart; their holds stay.
    let request = [first, second, abandoned, missing, abandoned];
    let expected = collection(
        &[abandoned],
        &[first, second],
        &[missing],
        record_len(&fx.dir, abandoned),
    );

    let before = listing(&fx.dir);
    assert_eq!(collect(&fx.dir, &request, false).unwrap(), expected);
    assert_eq!(listing(&fx.dir), before, "a preview changes nothing");

    assert_eq!(collect(&fx.dir, &request, true).unwrap(), expected);
    let mut after = before;
    after.remove(&revision_name(abandoned)).unwrap();
    assert_eq!(listing(&fx.dir), after, "only the eligible draft is gone");

    // Workspace B keeps reviewing the older draft with a fresh handle.
    let store = open(&fx.dir);
    assert_eq!(store.revision(first).unwrap(), fx.first);
    assert_eq!(store.revision(second).unwrap(), fx.second);
    assert_eq!(
        store.revision(Fixture::id(&fx.unrequested)).unwrap(),
        fx.unrequested
    );
    assert!(matches!(
        store.revision(abandoned),
        Err(Error::Missing { .. })
    ));
    let index = store.rebuild().unwrap();
    assert!(!index.revisions.contains(&abandoned));
    assert_eq!(index.snapshots, [fx.base.tree_id()]);
    assert_eq!(index.decisions, [fx.decision.id()]);
    assert_eq!(index.releases, [fx.release]);
    drop(store);

    // A lost reply is retried: the collected draft is now merely absent.
    assert_eq!(
        collect(&fx.dir, &request, true).unwrap(),
        collection(&[], &[first, second], &[abandoned, missing], 0)
    );

    // B finishes its review and releases the hold; A still holds its own.
    {
        let mut store = open(&fx.dir);
        store.unpin_revision(b, first).unwrap();
        store.unpin_revision(b, first).unwrap();
        assert_eq!(store.pinned_revisions(b).unwrap(), NONE);
        assert_eq!(store.pinned_revisions(a).unwrap(), [second]);
    }
    let len = record_len(&fx.dir, first);
    assert_eq!(
        collect(&fx.dir, &[first, second], true).unwrap(),
        collection(&[first], &[second], &[], len)
    );
    assert!(!revision_path(&fx.dir, first).exists());
    assert!(revision_path(&fx.dir, second).exists());
    assert!(revision_path(&fx.dir, Fixture::id(&fx.unrequested)).exists());
}

#[test]
fn decisions_and_releases_protect_their_revisions() {
    let fx = Fixture::new("references");
    let ids = [&fx.left, &fx.right, &fx.shipped].map(Fixture::id);
    let before = listing(&fx.dir);
    assert_eq!(
        collect(&fx.dir, &ids, true).unwrap(),
        collection(&[], &ids, &[], 0)
    );
    assert_eq!(listing(&fx.dir), before);
    let store = open(&fx.dir);
    assert_eq!(store.release(fx.release).unwrap().revisions, sorted(ids));
    assert_eq!(store.decision(fx.decision.id()).unwrap(), fx.decision);
    drop(store);

    // Without a release, the decision alone keeps both participants.
    let (dir, left, right, loose) = Fixture::decision_only("decision-only");
    let ids = [&left, &right, &loose].map(Fixture::id);
    let len = record_len(&dir, Fixture::id(&loose));
    assert_eq!(
        collect(&dir, &ids, true).unwrap(),
        collection(&[Fixture::id(&loose)], &[ids[0], ids[1]], &[], len)
    );
    open(&dir).rebuild().unwrap();
}

#[test]
fn collection_recomputes_instead_of_trusting_a_preview() {
    let fx = Fixture::new("no-saved-plan");
    let abandoned = Fixture::id(&fx.abandoned);
    let len = record_len(&fx.dir, abandoned);
    let preview = collect(&fx.dir, &[abandoned], false).unwrap();
    assert_eq!(preview, collection(&[abandoned], &[], &[], len));

    // A workspace takes a hold after the preview.
    open(&fx.dir)
        .pin_revision(owner("late"), abandoned)
        .unwrap();
    assert_eq!(
        collect(&fx.dir, &[abandoned], true).unwrap(),
        collection(&[], &[abandoned], &[], 0)
    );
    assert!(revision_path(&fx.dir, abandoned).exists());

    // A decision recorded after a preview protects its participants too.
    open(&fx.dir)
        .unpin_revision(owner("late"), abandoned)
        .unwrap();
    let first = Fixture::id(&fx.first);
    let both = [abandoned, first];
    let lens = record_len(&fx.dir, abandoned) + record_len(&fx.dir, first);
    assert_eq!(
        collect(&fx.dir, &both, false).unwrap(),
        collection(&both, &[], &[], lens)
    );
    let Err(ComposeError::Conflicts(conflicts)) =
        compose(&fx.base, &[fx.abandoned.clone(), fx.first.clone()])
    else {
        panic!("the drafts must conflict");
    };
    open(&fx.dir)
        .put_decision(&conflicts[0].choose("abandoned").unwrap())
        .unwrap();
    assert_eq!(
        collect(&fx.dir, &both, true).unwrap(),
        collection(&[], &both, &[], 0)
    );
}

#[test]
fn holds_are_durable_idempotent_hard_links() {
    let fx = Fixture::new("holds");
    let (a, b) = (owner("workspace-a"), owner("workspace-b"));
    let first = Fixture::id(&fx.first);
    let record = revision_path(&fx.dir, first);
    let link = fx.dir.join(pin_name(a, first));

    let mut store = open(&fx.dir);
    let keys = store.backend_mut().keys().unwrap();
    store.pin_revision(a, first).unwrap();
    let after_first = listing(&fx.dir);
    store.pin_revision(a, first).unwrap();
    assert_eq!(
        listing(&fx.dir),
        after_first,
        "a retried hold changes nothing"
    );

    let linked = fs::symlink_metadata(&link).unwrap();
    let target = fs::symlink_metadata(&record).unwrap();
    assert!(
        linked.file_type().is_file(),
        "a hold is never a symbolic link"
    );
    assert_eq!((linked.dev(), linked.ino()), (target.dev(), target.ino()));
    assert_eq!(target.nlink(), 2);
    assert_eq!(
        store.backend_mut().keys().unwrap(),
        keys,
        "holds are local and never listed as records"
    );
    store.rebuild().unwrap();
    assert_eq!(store.pinned_revisions(a).unwrap(), [first]);
    assert_eq!(store.pinned_revisions(b).unwrap(), NONE);
    drop(store);

    // Holds outlive the handle that took them.
    let mut store = open(&fx.dir);
    assert_eq!(store.pinned_revisions(a).unwrap(), [first]);
    store.pin_revision(b, first).unwrap();
    store.unpin_revision(a, first).unwrap();
    assert!(!link.exists());
    assert_eq!(store.pinned_revisions(a).unwrap(), NONE);
    assert_eq!(store.pinned_revisions(b).unwrap(), [first]);
    drop(store);
    assert_eq!(
        collect(&fx.dir, &[first], true).unwrap(),
        collection(&[], &[first], &[], 0),
        "any remaining owner keeps the revision"
    );

    // Releasing someone else's hold never removes it.
    let mut store = open(&fx.dir);
    store.unpin_revision(a, first).unwrap();
    assert_eq!(store.pinned_revisions(b).unwrap(), [first]);

    // A hold names a stored, valid revision.
    let before = listing(&fx.dir);
    assert!(store.pin_revision(a, unknown(0x11)).is_err());
    assert_eq!(listing(&fx.dir), before);
}

#[test]
fn a_hold_on_a_damaged_revision_is_refused() {
    let fx = Fixture::new("hold-damaged");
    let first = Fixture::id(&fx.first);
    fs::write(revision_path(&fx.dir, first), b"{not json").unwrap();
    let before = listing(&fx.dir);
    assert!(open(&fx.dir).pin_revision(owner("a"), first).is_err());
    assert_eq!(listing(&fx.dir), before);
}

#[test]
fn releasing_a_replaced_hold_is_refused() {
    let fx = Fixture::new("hold-replaced");
    let a = owner("workspace-a");
    let first = Fixture::id(&fx.first);
    open(&fx.dir).pin_revision(a, first).unwrap();
    // Something replaced the hold with a copy that no longer links the record.
    let link = fx.dir.join(pin_name(a, first));
    let bytes = fs::read(&link).unwrap();
    fs::remove_file(&link).unwrap();
    fs::write(&link, bytes).unwrap();
    let before = listing(&fx.dir);
    assert!(open(&fx.dir).unpin_revision(a, first).is_err());
    assert_eq!(listing(&fx.dir), before);
}

#[test]
fn private_stages_are_ignored_and_kept() {
    let fx = Fixture::new("stages");
    let stage = fx.dir.join(format!(".litze-tmp-{}", "0".repeat(32)));
    fs::write(&stage, b"half").unwrap();
    let abandoned = Fixture::id(&fx.abandoned);
    let len = record_len(&fx.dir, abandoned);
    assert_eq!(
        collect(&fx.dir, &[abandoned], true).unwrap(),
        collection(&[abandoned], &[], &[], len)
    );
    assert_eq!(fs::read(&stage).unwrap(), b"half");
}

#[test]
fn the_result_serializes_with_stable_field_names() {
    let fx = Fixture::new("json");
    let abandoned = Fixture::id(&fx.abandoned);
    let first = Fixture::id(&fx.first);
    open(&fx.dir).pin_revision(owner("a"), first).unwrap();
    let missing = unknown(0x22);
    let result = collect(&fx.dir, &[abandoned, first, missing], false).unwrap();
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        serde_json::json!({
            "eligible": [abandoned.to_string()],
            "protected": [first.to_string()],
            "absent": [missing.to_string()],
            "bytes": record_len(&fx.dir, abandoned),
        })
    );
}

/// One way a store can be damaged, and what repairs it.
struct Damage {
    name: &'static str,
    apply: fn(&Fixture) -> Repair,
}

enum Repair {
    Remove(PathBuf),
    Restore(PathBuf, Vec<u8>),
}

fn hard_link(dir: &Path, from: RevisionId, name: &str) -> Repair {
    let path = dir.join(name);
    fs::hard_link(revision_path(dir, from), &path).unwrap();
    Repair::Remove(path)
}

fn take(dir: &Path, id: RevisionId) -> Repair {
    let path = revision_path(dir, id);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    Repair::Restore(path, bytes)
}

const DAMAGE: &[Damage] = &[
    Damage {
        name: "unknown name",
        apply: |fx| {
            let path = fx.dir.join("notes.txt");
            fs::write(&path, b"x").unwrap();
            Repair::Remove(path)
        },
    },
    Damage {
        name: "directory",
        apply: |fx| {
            let path = fx.dir.join("nested");
            fs::create_dir(&path).unwrap();
            Repair::Remove(path)
        },
    },
    Damage {
        name: "symbolic link record",
        apply: |fx| {
            let path = revision_path(&fx.dir, unknown(0x33));
            symlink(revision_path(&fx.dir, Fixture::id(&fx.first)), &path).unwrap();
            Repair::Remove(path)
        },
    },
    Damage {
        name: "malformed unrelated draft",
        apply: |fx| {
            let path = revision_path(&fx.dir, Fixture::id(&fx.unrequested));
            let bytes = fs::read(&path).unwrap();
            fs::write(&path, b"{not json").unwrap();
            Repair::Restore(path, bytes)
        },
    },
    Damage {
        name: "malformed candidate",
        apply: |fx| {
            let path = revision_path(&fx.dir, Fixture::id(&fx.abandoned));
            let bytes = fs::read(&path).unwrap();
            fs::write(&path, b"[]").unwrap();
            Repair::Restore(path, bytes)
        },
    },
    Damage {
        name: "decision participant missing",
        apply: |fx| take(&fx.dir, Fixture::id(&fx.left)),
    },
    Damage {
        name: "released revision missing",
        apply: |fx| take(&fx.dir, Fixture::id(&fx.shipped)),
    },
    Damage {
        name: "malformed hold name",
        apply: |fx| {
            hard_link(
                &fx.dir,
                Fixture::id(&fx.abandoned),
                &format!("{PIN_PREFIX}xyz"),
            )
        },
    },
    Damage {
        name: "uppercase hold owner",
        apply: |fx| {
            let id = Fixture::id(&fx.abandoned);
            let name = pin_name(owner("a"), id);
            let upper = format!(
                "{PIN_PREFIX}{}{}",
                name[PIN_PREFIX.len()..PIN_PREFIX.len() + 64].to_uppercase(),
                &name[PIN_PREFIX.len() + 64..]
            );
            hard_link(&fx.dir, id, &upper)
        },
    },
    Damage {
        name: "hold with a trailing suffix",
        apply: |fx| {
            let id = Fixture::id(&fx.abandoned);
            hard_link(&fx.dir, id, &format!("{}-0", pin_name(owner("a"), id)))
        },
    },
    Damage {
        name: "hold as a symbolic link",
        apply: |fx| {
            let id = Fixture::id(&fx.abandoned);
            let path = fx.dir.join(pin_name(owner("a"), id));
            symlink(revision_name(id), &path).unwrap();
            Repair::Remove(path)
        },
    },
    Damage {
        name: "hold as a copy",
        apply: |fx| {
            let id = Fixture::id(&fx.abandoned);
            let path = fx.dir.join(pin_name(owner("a"), id));
            fs::copy(revision_path(&fx.dir, id), &path).unwrap();
            Repair::Remove(path)
        },
    },
    Damage {
        name: "hold linked to another record",
        apply: |fx| {
            let name = pin_name(owner("a"), Fixture::id(&fx.abandoned));
            hard_link(&fx.dir, Fixture::id(&fx.unrequested), &name)
        },
    },
    Damage {
        name: "hold on a missing revision",
        apply: |fx| {
            let name = pin_name(owner("a"), unknown(0x44));
            hard_link(&fx.dir, Fixture::id(&fx.unrequested), &name)
        },
    },
    Damage {
        name: "hold as a directory",
        apply: |fx| {
            let path = fx
                .dir
                .join(pin_name(owner("a"), Fixture::id(&fx.abandoned)));
            fs::create_dir(&path).unwrap();
            Repair::Remove(path)
        },
    },
];

#[test]
fn damaged_stores_fail_before_anything_is_removed() {
    for (n, damage) in DAMAGE.iter().enumerate() {
        let fx = Fixture::new(&format!("damage-{n}"));
        let abandoned = Fixture::id(&fx.abandoned);
        let repair = (damage.apply)(&fx);
        let before = listing(&fx.dir);
        for apply in [false, true] {
            let result = collect(&fx.dir, &[abandoned], apply);
            assert!(
                result.is_err() && !would_block(&result),
                "{}: apply={apply} {result:?}",
                damage.name
            );
            assert_eq!(listing(&fx.dir), before, "{}", damage.name);
        }

        match repair {
            Repair::Remove(path) if path.is_dir() && !path.is_symlink() => {
                fs::remove_dir(path).unwrap();
            }
            Repair::Remove(path) => fs::remove_file(path).unwrap(),
            Repair::Restore(path, bytes) => fs::write(path, bytes).unwrap(),
        }
        let len = record_len(&fx.dir, abandoned);
        assert_eq!(
            collect(&fx.dir, &[abandoned], true).unwrap(),
            collection(&[abandoned], &[], &[], len),
            "{}: retry after repair",
            damage.name
        );
        open(&fx.dir).rebuild().unwrap();
        fs::remove_dir_all(&fx.dir).unwrap();
    }
}

#[test]
fn every_interrupted_sweep_is_completed_by_a_retry() {
    let held = owner("holder");
    for mask in 0_u8..8 {
        let fx = Fixture::new(&format!("sweep-{mask}"));
        let eligible = [&fx.abandoned, &fx.first, &fx.unrequested].map(Fixture::id);
        let second = Fixture::id(&fx.second);
        open(&fx.dir).pin_revision(held, second).unwrap();
        let mut request = eligible.to_vec();
        request.push(second);

        // A crash left this subset of the eligible drafts already removed.
        let (gone, left): (Vec<_>, Vec<_>) = eligible
            .iter()
            .enumerate()
            .partition(|&(bit, _)| mask & (1 << bit) != 0);
        let gone: Vec<RevisionId> = gone.into_iter().map(|(_, &id)| id).collect();
        let left: Vec<RevisionId> = left.into_iter().map(|(_, &id)| id).collect();
        for &id in &gone {
            fs::remove_file(revision_path(&fx.dir, id)).unwrap();
        }
        let len = left.iter().map(|&id| record_len(&fx.dir, id)).sum();
        assert_eq!(
            collect(&fx.dir, &request, true).unwrap(),
            collection(&left, &[second], &gone, len),
            "mask {mask}"
        );
        assert_eq!(
            collect(&fx.dir, &request, true).unwrap(),
            collection(&[], &[second], &eligible, 0),
            "mask {mask}"
        );
        let store = open(&fx.dir);
        let index = store.rebuild().unwrap();
        assert!(eligible.iter().all(|id| !index.revisions.contains(id)));
        assert_eq!(store.revision(second).unwrap(), fx.second);
        assert_eq!(store.pinned_revisions(held).unwrap(), [second]);
        drop(store);
        fs::remove_dir_all(&fx.dir).unwrap();
    }
}

#[test]
fn an_open_handle_in_this_process_blocks_collection() {
    let fx = Fixture::new("local-handle");
    let abandoned = Fixture::id(&fx.abandoned);
    let store = open(&fx.dir);
    let before = listing(&fx.dir);
    assert!(would_block(&collect(&fx.dir, &[abandoned], false)));
    assert!(would_block(&collect(&fx.dir, &[abandoned], true)));
    assert_eq!(listing(&fx.dir), before);
    drop(store);
    assert_eq!(
        collect(&fx.dir, &[abandoned], true).unwrap().eligible,
        [abandoned]
    );
}

/// Starts this test binary as a helper process with `role`.
fn child(role: &str, dir: &Path, arg: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "gc_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_ROLE, role)
        .env(CHILD_DIR, dir)
        .env(CHILD_ARG, arg);
    command
}

/// Reads the child's output until it reports `marker`.
fn await_marker(stdout: &mut BufReader<ChildStdout>, marker: &str) {
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            stdout.read_line(&mut line).unwrap(),
            0,
            "child exited early"
        );
        if line.contains(marker) {
            return;
        }
    }
}

/// A child that holds a store handle until its input closes.
struct Holder {
    process: Child,
    stdout: BufReader<ChildStdout>,
}

impl Holder {
    fn start(dir: &Path) -> Self {
        let mut process = child("hold", dir, "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        await_marker(&mut stdout, "LITZE-HELD");
        Self { process, stdout }
    }

    fn release(mut self) {
        drop(self.process.stdin.take());
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        assert!(self.process.wait().unwrap().success(), "{rest}");
    }
}

fn parse_ids(text: &str) -> Vec<RevisionId> {
    text.split(',')
        .filter(|id| !id.is_empty())
        .map(|id| id.parse().unwrap())
        .collect()
}

/// Runs only inside a helper process started by the tests below.
#[test]
fn gc_child() {
    let (Ok(role), Ok(dir), Ok(arg)) = (
        std::env::var(CHILD_ROLE),
        std::env::var(CHILD_DIR),
        std::env::var(CHILD_ARG),
    ) else {
        return;
    };
    match role.as_str() {
        "hold" => {
            let store = open(Path::new(&dir));
            store.rebuild().unwrap();
            println!("LITZE-HELD");
            std::io::stdout().flush().unwrap();
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            drop(store);
        }
        "pin" => {
            let mut store = open(Path::new(&dir));
            for id in parse_ids(&arg) {
                store.pin_revision(owner("child"), id).unwrap();
            }
            println!("LITZE-PINNED");
            std::io::stdout().flush().unwrap();
            // The workspace process dies without dropping its handle.
            std::process::exit(CHILD_EXIT);
        }
        "collect" => {
            let result = collect(Path::new(&dir), &parse_ids(&arg), true);
            if would_block(&result) {
                println!("LITZE-GC blocked");
            } else {
                println!(
                    "LITZE-GC {}",
                    serde_json::to_string(&result.unwrap()).unwrap()
                );
            }
        }
        other => panic!("unknown role {other}"),
    }
}

fn join(ids: &[RevisionId]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn a_handle_in_another_process_blocks_collection() {
    let fx = Fixture::new("remote-handle");
    let abandoned = Fixture::id(&fx.abandoned);
    let holder = Holder::start(&fx.dir);
    let before = listing(&fx.dir);
    assert!(would_block(&collect(&fx.dir, &[abandoned], false)));
    assert!(would_block(&collect(&fx.dir, &[abandoned], true)));
    assert_eq!(listing(&fx.dir), before);

    // Two readers in separate processes share the store.
    let second = Holder::start(&fx.dir);
    holder.release();
    assert!(would_block(&collect(&fx.dir, &[abandoned], true)));
    second.release();

    let len = record_len(&fx.dir, abandoned);
    assert_eq!(
        collect(&fx.dir, &[abandoned], true).unwrap(),
        collection(&[abandoned], &[], &[], len)
    );
}

#[test]
fn collection_in_another_process_waits_for_this_handle() {
    let fx = Fixture::new("remote-collect");
    let abandoned = Fixture::id(&fx.abandoned);
    let store = open(&fx.dir);
    let before = listing(&fx.dir);
    let output = child("collect", &fx.dir, &join(&[abandoned]))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("LITZE-GC blocked"), "{stdout}");
    assert_eq!(listing(&fx.dir), before);
    drop(store);

    let len = record_len(&fx.dir, abandoned);
    let output = child("collect", &fx.dir, &join(&[abandoned]))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}");
    let json = stdout
        .lines()
        .find_map(|line| line.split_once("LITZE-GC ").map(|(_, json)| json))
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(
        value,
        serde_json::to_value(collection(&[abandoned], &[], &[], len)).unwrap()
    );
    assert!(!revision_path(&fx.dir, abandoned).exists());
}

#[test]
fn holds_outlive_the_workspace_process() {
    let fx = Fixture::new("process-hold");
    let ids = [&fx.first, &fx.abandoned].map(Fixture::id);
    let output = child("pin", &fx.dir, &join(&ids)).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(CHILD_EXIT), "{stdout}");
    assert!(stdout.contains("LITZE-PINNED"), "{stdout}");

    let second = Fixture::id(&fx.second);
    let len = record_len(&fx.dir, second);
    let mut request = ids.to_vec();
    request.push(second);
    assert_eq!(
        collect(&fx.dir, &request, true).unwrap(),
        collection(&[second], &ids, &[], len)
    );
    assert_eq!(
        open(&fx.dir)
            .pinned_revisions(owner("child"))
            .unwrap()
            .len(),
        2
    );
}

fn seeds() -> std::ops::Range<u64> {
    if let Some(seed) = std::env::var("LITZE_GC_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
    {
        return seed..seed + 1;
    }
    let count = std::env::var("LITZE_GC_SEEDS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(24);
    0..count
}

#[test]
fn seeded_model_matches_the_store() {
    let steps = std::env::var("LITZE_GC_STEPS")
        .ok()
        .and_then(|steps| steps.parse().ok())
        .unwrap_or(80);
    let seeds = seeds();
    let single = seeds.end - seeds.start == 1;
    let mut coverage = model::Coverage::default();
    for seed in seeds {
        coverage.add(&model::run(seed, steps));
    }
    // A replay of one seed need not reach every path.
    println!("model coverage: {coverage:?}");
    assert!(single || coverage.complete(), "{coverage:?}");
}
