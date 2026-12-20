//! The real disk driver, including process crashes at every write boundary.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    missing_docs
)]

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;

use litze::{Change, Check, ComposeError, Resolution, Snapshot, compose, compose_with};
use litze_store::{Backend, Disk, Release, Store};

const STAGE: &str = ".litze-tmp-";
const CRASH_EXIT: i32 = 86;
const CRASH_DIR: &str = "LITZE_CRASH_DIR";
const CRASH_AT: &str = "LITZE_CRASH_AT";
const NONE: [String; 0] = [];

/// A fresh, empty directory under Cargo's per-target scratch space,
/// replacing what an earlier run left there.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("litze-disk-{name}"));
    match fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => panic!("{err}"),
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn key(kind: &str, fill: char) -> String {
    format!("{kind}-{}", fill.to_string().repeat(64))
}

fn stages(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(STAGE))
        .collect();
    names.sort();
    names
}

/// Install a standalone test record with no dependencies or competing writer.
fn persist(disk: &mut Disk, key: &str, bytes: &[u8]) -> io::Result<()> {
    if let Some(existing) = disk.read(key)? {
        assert_eq!(existing, bytes);
        return disk.sync_dir();
    }
    disk.stage(bytes)?;
    disk.sync_staged()?;
    let installed = disk.install(key);
    disk.clear_stage()?;
    installed?;
    disk.sync_dir()
}

#[test]
fn open_requires_an_existing_directory() {
    let dir = fresh("open");
    let missing = dir.join("missing");
    assert_eq!(
        Disk::open(&missing).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert!(!missing.exists(), "open never creates the directory");
    let file = dir.join("file");
    fs::write(&file, b"x").unwrap();
    assert!(Disk::open(&file).is_err());
    let fifo = dir.join("pipe");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    assert!(Disk::open(&fifo).is_err());
    assert_eq!(
        Disk::open(&dir).unwrap().path(),
        fs::canonicalize(&dir).unwrap()
    );
}

#[test]
fn installed_records_are_readable_and_never_replaced() {
    let dir = fresh("install");
    let mut disk = Disk::open(&dir).unwrap();
    let tree = key("tree", 'a');
    assert_eq!(disk.read(&tree).unwrap(), None);
    persist(&mut disk, &tree, b"first").unwrap();
    assert_eq!(disk.read(&tree).unwrap().as_deref(), Some(&b"first"[..]));
    assert_eq!(disk.keys().unwrap(), std::slice::from_ref(&tree));

    disk.stage(b"second").unwrap();
    disk.sync_staged().unwrap();
    assert_eq!(
        disk.install(&tree).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    disk.clear_stage().unwrap();
    disk.clear_stage().unwrap();
    assert_eq!(disk.read(&tree).unwrap().as_deref(), Some(&b"first"[..]));
    assert_eq!(stages(&dir), NONE);
}

#[test]
fn invalid_keys_and_missing_stages_are_rejected() {
    let dir = fresh("keys");
    let mut disk = Disk::open(&dir).unwrap();
    let hex = "a".repeat(64);
    let bad = [
        String::new(),
        "junk".to_string(),
        "../tree".to_string(),
        format!("/tmp/tree-{hex}"),
        format!("../tree-{hex}"),
        format!("tree-{hex}/.."),
        format!("blob-{hex}"),
        format!("tree-{}", "A".repeat(64)),
        format!("tree-{}", "a".repeat(63)),
        format!("tree-{hex}a"),
        format!("{STAGE}{}", "a".repeat(32)),
    ];
    assert_eq!(
        disk.install(&key("tree", '0')).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(disk.sync_staged().is_err());
    disk.stage(b"bytes").unwrap();
    for key in &bad {
        assert_eq!(
            disk.read(key).unwrap_err().kind(),
            ErrorKind::InvalidInput,
            "{key}"
        );
        assert_eq!(
            disk.install(key).unwrap_err().kind(),
            ErrorKind::InvalidInput,
            "{key}"
        );
    }
    disk.clear_stage().unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn stages_are_private_unique_and_replaced_per_handle() {
    let dir = fresh("stages");
    let mut one = Disk::open(&dir).unwrap();
    let mut two = Disk::open(&dir).unwrap();
    one.stage(b"one").unwrap();
    two.stage(b"two").unwrap();
    let both = stages(&dir);
    assert_eq!(both.len(), 2, "independent handles never share a stage");
    for name in &both {
        let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(one.keys().unwrap(), NONE);

    // Staging again replaces only this handle's previous stage.
    one.stage(b"again").unwrap();
    let after = stages(&dir);
    assert_eq!(after.len(), 2);
    assert_eq!(after.iter().filter(|name| both.contains(name)).count(), 1);
    one.clear_stage().unwrap();
    two.clear_stage().unwrap();
    assert_eq!(stages(&dir), NONE);
}

#[test]
fn orphan_stages_are_ignored_and_left_alone() {
    let dir = fresh("orphans");
    let mut crashed = Disk::open(&dir).unwrap();
    crashed.stage(b"half").unwrap();
    drop(crashed);
    let orphan = stages(&dir);
    assert_eq!(orphan.len(), 1);

    let index = Store::new(Disk::open(&dir).unwrap()).rebuild().unwrap();
    assert!(index.snapshots.is_empty() && index.releases.is_empty());

    let mut disk = Disk::open(&dir).unwrap();
    let tree = key("tree", 'b');
    persist(&mut disk, &tree, b"whole").unwrap();
    assert_eq!(disk.keys().unwrap(), [tree]);
    assert_eq!(
        stages(&dir),
        orphan,
        "another writer's stage is never removed"
    );
}

#[test]
fn racing_writers_install_exactly_one_record() {
    const WRITERS: usize = 8;
    let dir = fresh("race");
    let tree = key("tree", 'c');
    let barrier = Barrier::new(WRITERS);
    let won: Vec<bool> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let (dir, tree, barrier) = (&dir, &tree, &barrier);
                scope.spawn(move || {
                    let mut disk = Disk::open(dir).unwrap();
                    disk.stage(format!("writer {writer}").as_bytes()).unwrap();
                    disk.sync_staged().unwrap();
                    barrier.wait();
                    let result = disk.install(tree);
                    disk.clear_stage().unwrap();
                    disk.sync_dir().unwrap();
                    match result {
                        Ok(()) => true,
                        Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
                        Err(err) => panic!("{err}"),
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    let winner = won.iter().position(|won| *won).unwrap();
    assert_eq!(won.iter().filter(|won| **won).count(), 1);
    let disk = Disk::open(&dir).unwrap();
    assert_eq!(disk.keys().unwrap(), std::slice::from_ref(&tree));
    assert_eq!(
        disk.read(&tree).unwrap().unwrap(),
        format!("writer {winner}").as_bytes()
    );
    assert_eq!(stages(&dir), NONE);
}

#[test]
fn unexpected_names_are_listed_for_strict_checking() {
    let dir = fresh("names");
    let names = [
        "junk".to_string(),
        format!("{STAGE}zz"),
        format!("{STAGE}{}", "A".repeat(32)),
        format!("{STAGE}{}", "a".repeat(31)),
        format!("tree-{}", "A".repeat(64)),
    ];
    for name in &names {
        fs::write(dir.join(name), b"x").unwrap();
    }
    fs::write(dir.join(format!("{STAGE}{}", "0".repeat(32))), b"x").unwrap();
    let disk = Disk::open(&dir).unwrap();
    let mut expected = names.to_vec();
    expected.sort();
    assert_eq!(
        disk.keys().unwrap(),
        expected,
        "only valid stage names are hidden"
    );
    let store = Store::new(disk);
    for name in names.into_iter().rev() {
        assert!(store.rebuild().is_err());
        fs::remove_file(dir.join(name)).unwrap();
    }
    assert!(store.rebuild().is_ok());
}

#[test]
fn links_and_other_entries_fail_closed() {
    let dir = fresh("entries");
    let mut disk = Disk::open(&dir).unwrap();
    let real = key("tree", 'd');
    persist(&mut disk, &real, b"real").unwrap();

    let linked = key("tree", 'e');
    symlink(dir.join(&real), dir.join(&linked)).unwrap();
    assert_eq!(
        disk.read(&linked).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(disk.keys().unwrap_err().kind(), ErrorKind::InvalidData);
    fs::remove_file(dir.join(&linked)).unwrap();

    let folder = key("revision", 'f');
    fs::create_dir(dir.join(&folder)).unwrap();
    assert_eq!(
        disk.read(&folder).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert!(disk.keys().is_err());
    fs::remove_dir(dir.join(&folder)).unwrap();

    let stage_dir = format!("{STAGE}{}", "1".repeat(32));
    fs::create_dir(dir.join(&stage_dir)).unwrap();
    assert!(
        disk.keys().is_err(),
        "a stage name must still be a regular file"
    );
    fs::remove_dir(dir.join(&stage_dir)).unwrap();
    assert_eq!(disk.keys().unwrap(), [real]);
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_names_fail_closed() {
    use std::os::unix::ffi::OsStrExt;
    let dir = fresh("utf8");
    fs::write(dir.join(std::ffi::OsStr::from_bytes(b"tree-\xff")), b"x").unwrap();
    assert_eq!(
        Disk::open(&dir).unwrap().keys().unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

// Process crashes. The child runs the scenario from
// docs/distributed-scorecard.md and exits at the nth successful write.

/// Delegates to [`Disk`] and terminates the process after a successful
/// write, before the caller sees the result.
struct Crashing {
    disk: Disk,
    remaining: u64,
}

impl Crashing {
    fn boundary(&mut self, result: io::Result<()>) -> io::Result<()> {
        result?;
        self.remaining -= 1;
        if self.remaining == 0 {
            std::process::exit(CRASH_EXIT);
        }
        Ok(())
    }
}

impl Backend for Crashing {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.disk.read(key)
    }
    fn keys(&self) -> io::Result<Vec<String>> {
        self.disk.keys()
    }
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.disk.stage(bytes);
        self.boundary(result)
    }
    fn sync_staged(&mut self) -> io::Result<()> {
        let result = self.disk.sync_staged();
        self.boundary(result)
    }
    fn install(&mut self, key: &str) -> io::Result<()> {
        let result = self.disk.install(key);
        self.boundary(result)
    }
    fn clear_stage(&mut self) -> io::Result<()> {
        let result = self.disk.clear_stage();
        self.boundary(result)
    }
    fn sync_dir(&mut self) -> io::Result<()> {
        let result = self.disk.sync_dir();
        self.boundary(result)
    }
}

/// Two offline agents edit the same file; a reviewer chooses agent b.
struct Scenario {
    base: Snapshot,
    a: Change,
    b: Change,
    choice: Resolution,
}

impl Scenario {
    fn new() -> Self {
        let base = Snapshot::new([("retry", "attempts = 2")]);
        let mut a = base.fork("agent-a");
        a.write("retry", "attempts = 3");
        let mut b = base.fork("agent-b");
        b.write("retry", "attempts = 5");
        let (a, b) = (a.change(), b.change());
        let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &[a.clone(), b.clone()])
        else {
            panic!("the edits must conflict");
        };
        let choice = conflicts[0].choose("agent-b").unwrap();
        Self { base, a, b, choice }
    }

    /// Store everything and publish, reporting each acknowledgement.
    fn run<B: Backend>(&self, store: &mut Store<B>, ack: &mut dyn FnMut(&str)) -> Release {
        let tree = store.put_snapshot(&self.base).unwrap();
        ack(&format!("snapshot {tree}"));
        let a = store.put_revision(&self.a).unwrap();
        ack(&format!("revision {a}"));
        let b = store.put_revision(&self.b).unwrap();
        ack(&format!("revision {b}"));
        let decision = store.put_decision(&self.choice).unwrap();
        ack(&format!("decision {decision}"));

        let changes = [self.a.clone(), self.b.clone()];
        let candidate =
            compose_with(&self.base, &changes, std::slice::from_ref(&self.choice)).unwrap();
        let check = Check::new("chosen", |view| {
            (view.read_str("retry") == Some("attempts = 5"))
                .then_some(())
                .ok_or_else(|| "agent b's value is missing".to_string())
        });
        let checked = candidate.check(&[&check]);
        let mut revisions = vec![a, b];
        revisions.sort();
        let release = store
            .publish(&checked, tree, &revisions, &[decision])
            .unwrap();
        ack(&format!("release {}", release.candidate));
        release
    }
}

/// Runs only inside a child started by `every_write_boundary_survives_a_crash`.
#[test]
fn crash_child() {
    let (Ok(dir), Ok(at)) = (std::env::var(CRASH_DIR), std::env::var(CRASH_AT)) else {
        return;
    };
    let disk = Disk::open(dir).unwrap();
    let remaining = at.parse().unwrap();
    let mut store = Store::new(Crashing { disk, remaining });
    Scenario::new().run(&mut store, &mut |line| println!("LITZE-ACK {line}"));
    println!("LITZE-DONE");
}

#[test]
fn every_write_boundary_survives_a_crash() {
    let scenario = Scenario::new();
    let expected = scenario.run(
        &mut Store::new(Disk::open(fresh("expected")).unwrap()),
        &mut |_| {},
    );
    let exe = std::env::current_exe().unwrap();
    let mut crashes = 0;
    for at in 1_u64.. {
        let dir = fresh(&format!("crash-{at}"));
        let output = Command::new(&exe)
            .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
            .env(CRASH_DIR, &dir)
            .env(CRASH_AT, at.to_string())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let acks: Vec<&str> = stdout
            .lines()
            // The test runner may print its own prefix before the first ACK.
            .filter_map(|line| line.split_once("LITZE-ACK ").map(|(_, ack)| ack))
            .collect();
        if output.status.success() {
            assert!(stdout.contains("LITZE-DONE"), "{stdout}");
            assert_eq!(acks.len(), 5, "{stdout}");
            fs::remove_dir_all(&dir).unwrap();
            break;
        }
        assert_eq!(output.status.code(), Some(CRASH_EXIT), "{stdout}");
        crashes += 1;
        // The snapshot takes five operations. Each dependent record
        // adds a directory barrier before the five install operations.
        assert_eq!(acks.len() as u64, at / 6, "cut {at}: {stdout}");

        // Every acknowledged record survives, before any retry.
        let mut store = Store::new(Disk::open(&dir).unwrap());
        let index = store.rebuild().unwrap();
        for ack in &acks {
            let (kind, id) = ack.split_once(' ').unwrap();
            match kind {
                "snapshot" => {
                    assert_eq!(store.snapshot(id.parse().unwrap()).unwrap(), scenario.base);
                }
                "revision" => {
                    let id = id.parse().unwrap();
                    assert!([&scenario.a, &scenario.b].contains(&&store.revision(id).unwrap()));
                }
                "decision" => assert_eq!(
                    store.decision(id.parse().unwrap()).unwrap(),
                    scenario.choice
                ),
                other => panic!("unexpected acknowledgement {other}"),
            }
        }
        assert!(index.releases.len() <= 1);

        // Retrying the request yields one release that refers to the choice.
        let release = scenario.run(&mut store, &mut |_| {});
        assert_eq!(release, expected);
        let index = store.rebuild().unwrap();
        assert_eq!(index.releases, [expected.candidate]);
        assert_eq!(store.release(expected.candidate).unwrap(), expected);
        assert_eq!(
            store.revision(scenario.a.revision_id()).unwrap(),
            scenario.a
        );
        assert_eq!(
            store.revision(scenario.b.revision_id()).unwrap(),
            scenario.b
        );
        assert_eq!(expected.decisions, [scenario.choice.id()]);
        assert_eq!(scenario.choice.chosen(), scenario.b.revision_id());
        fs::remove_dir_all(&dir).unwrap();
    }
    assert_eq!(crashes, 5 + 4 * 6);
}

#[test]
fn a_lost_release_reply_is_retried_once() {
    let scenario = Scenario::new();
    // Count the writes of a complete run, then crash after the last one:
    // the release is durable but the caller never heard back.
    let mut counter = Store::new(Counting {
        disk: Disk::open(fresh("count")).unwrap(),
        writes: 0,
    });
    let expected = scenario.run(&mut counter, &mut |_| {});
    let writes = counter.into_backend().writes;

    let dir = fresh("lost-reply");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
        .env(CRASH_DIR, &dir)
        .env(CRASH_AT, writes.to_string())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(CRASH_EXIT));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("LITZE-ACK decision"));
    assert!(!stdout.contains("LITZE-ACK release"), "the reply was lost");

    let mut store = Store::new(Disk::open(&dir).unwrap());
    assert_eq!(
        store.rebuild().unwrap().releases,
        [expected.candidate],
        "already durable"
    );
    assert_eq!(scenario.run(&mut store, &mut |_| {}), expected);
    assert_eq!(store.rebuild().unwrap().releases, [expected.candidate]);
}

/// Counts successful writes without interrupting them.
struct Counting {
    disk: Disk,
    writes: u64,
}

impl Counting {
    fn count(&mut self, result: io::Result<()>) -> io::Result<()> {
        self.writes += u64::from(result.is_ok());
        result
    }
}

impl Backend for Counting {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.disk.read(key)
    }
    fn keys(&self) -> io::Result<Vec<String>> {
        self.disk.keys()
    }
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.disk.stage(bytes);
        self.count(result)
    }
    fn sync_staged(&mut self) -> io::Result<()> {
        let result = self.disk.sync_staged();
        self.count(result)
    }
    fn install(&mut self, key: &str) -> io::Result<()> {
        let result = self.disk.install(key);
        self.count(result)
    }
    fn clear_stage(&mut self) -> io::Result<()> {
        let result = self.disk.clear_stage();
        self.count(result)
    }
    fn sync_dir(&mut self) -> io::Result<()> {
        let result = self.disk.sync_dir();
        self.count(result)
    }
}

/// Hold both publishers after the initial read, so the second install
/// always races an existing release rather than taking the retry shortcut.
struct Racing<'a> {
    disk: Disk,
    ready: &'a Barrier,
}

impl Backend for Racing<'_> {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.disk.read(key)
    }
    fn keys(&self) -> io::Result<Vec<String>> {
        self.disk.keys()
    }
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.disk.stage(bytes)
    }
    fn sync_staged(&mut self) -> io::Result<()> {
        self.disk.sync_staged()
    }
    fn install(&mut self, key: &str) -> io::Result<()> {
        self.ready.wait();
        self.disk.install(key)
    }
    fn clear_stage(&mut self) -> io::Result<()> {
        self.disk.clear_stage()
    }
    fn sync_dir(&mut self) -> io::Result<()> {
        self.disk.sync_dir()
    }
}

#[test]
fn racing_publications_must_agree_on_evidence() {
    for same in [true, false] {
        let dir = fresh(&format!("publish-race-{same}"));
        let mut store = Store::new(Disk::open(&dir).unwrap());
        let scenario = Scenario::new();
        let tree = store.put_snapshot(&scenario.base).unwrap();
        let id = store.put_revision(&scenario.a).unwrap();
        let candidate = compose(&scenario.base, &[scenario.a]).unwrap();
        let ready = Barrier::new(2);
        let publish = |name| {
            let check = Check::new(name, |_| Ok(()));
            let checked = candidate.check(&[&check]);
            let mut writer = Store::new(Racing {
                disk: Disk::open(&dir).unwrap(),
                ready: &ready,
            });
            writer.publish(&checked, tree, &[id], &[])
        };
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| publish("original"));
            let second = publish(if same { "original" } else { "other" });
            [first.join().unwrap(), second]
        });
        let winner = store.release(candidate.id()).unwrap();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            if same { 2 } else { 1 }
        );
        for result in results {
            match result {
                Ok(release) => assert_eq!(release, winner),
                Err(litze_store::Error::ReleaseConflict {
                    candidate: conflict,
                }) if !same => {
                    assert_eq!(conflict, candidate.id());
                }
                Err(err) => panic!("unexpected error {err}"),
            }
        }
        assert_eq!(store.rebuild().unwrap().releases, [candidate.id()]);
        assert_eq!(stages(&dir), NONE);
    }
}
