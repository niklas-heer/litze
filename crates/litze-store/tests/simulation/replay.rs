//! One script drives both the simulated directory and the real disk
//! driver. The simulation records the exact backend calls of two
//! conflicting drafts, a decision and a release. A child process replays
//! the same script over [`Disk`] through a recorder and exits right after
//! the release's final directory sync, so the reply is lost. The parent
//! checks that both stores made the same calls and agree after the retry.

use std::cell::RefCell;
use std::fs;
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use litze::{Change, Check, ComposeError, Resolution, Snapshot, View, compose, compose_with};
use litze_store::{Backend, Disk, Error, Index, Release, Store};

use super::world::{Fault, Reboot, Sim, World};

const EXIT: i32 = 87;
const DIR: &str = "LITZE_REPLAY_DIR";
const CUT: &str = "LITZE_REPLAY_CUT";
const CALL: &str = "LITZE-REPLAY-CALL ";
const ACK: &str = "LITZE-REPLAY-ACK";

/// Two agents edit one file, a reviewer chooses agent-a.
struct Fixture {
    base: Snapshot,
    a: Change,
    b: Change,
    choice: Resolution,
}

impl Fixture {
    fn new() -> Self {
        let base = Snapshot::new([("config", "base")]);
        let draft = |name: &str, text: &str| {
            let mut workspace = base.fork(name);
            workspace.write("config", text);
            workspace.change()
        };
        let (a, b) = (draft("agent-a", "from a"), draft("agent-b", "from b"));
        let conflict = match compose(&base, &[a.clone(), b.clone()]) {
            Err(ComposeError::Conflicts(found)) => found.into_iter().next(),
            _ => None,
        }
        .expect("agent-a and agent-b conflict");
        let choice = conflict.choose("agent-a").expect("agent-a takes part");
        Self { base, a, b, choice }
    }

    /// The shared script: every store, simulated or real, runs exactly this.
    fn run<B: Backend>(&self, store: &mut Store<B>) -> Result<Release, Error> {
        let tree = store.put_snapshot(&self.base)?;
        let revisions = [store.put_revision(&self.a)?, store.put_revision(&self.b)?];
        let decision = store.put_decision(&self.choice)?;
        let candidate = compose_with(
            &self.base,
            &[self.a.clone(), self.b.clone()],
            std::slice::from_ref(&self.choice),
        )
        .expect("the choice resolves the conflict");
        let readable = Check::new("readable", |view: &dyn View| {
            view.read("config")
                .map(|_| ())
                .ok_or_else(|| "no config".into())
        });
        store.publish(
            &candidate.check(&[&readable]),
            tree,
            &revisions,
            &[decision],
        )
    }
}

/// Delegates to [`Disk`], naming each call as [`Sim`] does. With a cut,
/// the process exits right after that call takes effect.
struct Recorder {
    disk: Disk,
    calls: RefCell<Vec<String>>,
    cut: Option<usize>,
}

impl Recorder {
    const fn new(disk: Disk, cut: Option<usize>) -> Self {
        Self {
            disk,
            calls: RefCell::new(Vec::new()),
            cut,
        }
    }

    fn call<T>(&self, name: String, result: io::Result<T>) -> io::Result<T> {
        let mut calls = self.calls.borrow_mut();
        if self.cut.is_some() {
            let mut out = io::stdout().lock();
            writeln!(out, "{CALL}{name}").and_then(|()| out.flush())?;
        }
        calls.push(name);
        if result.is_ok() && self.cut == Some(calls.len()) {
            std::process::exit(EXIT);
        }
        result
    }
}

impl Backend for Recorder {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.call(format!("read({key})"), self.disk.read(key))
    }
    fn keys(&self) -> io::Result<Vec<String>> {
        self.call("keys".to_owned(), self.disk.keys())
    }
    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.disk.stage(bytes);
        self.call(format!("stage({} bytes)", bytes.len()), result)
    }
    fn sync_staged(&mut self) -> io::Result<()> {
        let result = self.disk.sync_staged();
        self.call("sync_staged".to_owned(), result)
    }
    fn install(&mut self, key: &str) -> io::Result<()> {
        let result = self.disk.install(key);
        self.call(format!("install({key})"), result)
    }
    fn clear_stage(&mut self) -> io::Result<()> {
        let result = self.disk.clear_stage();
        self.call("clear_stage".to_owned(), result)
    }
    fn sync_dir(&mut self) -> io::Result<()> {
        let result = self.disk.sync_dir();
        self.call("sync_dir".to_owned(), result)
    }
}

/// What a store holds once the retried release was acknowledged.
#[derive(Debug, PartialEq)]
struct Outcome {
    restored: (Release, Snapshot),
    retried: Release,
    retry_calls: Vec<String>,
    drafts: [Change; 2],
    index: Index,
}

fn outcome<B: Backend>(
    fixture: &Fixture,
    store: &mut Store<B>,
    candidate: litze::CandidateId,
    calls: impl Fn(&mut Store<B>) -> Vec<String>,
) -> Outcome {
    let restored = store.restore(candidate).expect("the release is durable");
    let before = calls(store).len();
    let retried = fixture.run(store).expect("the retry is acknowledged");
    let retry_calls = calls(store).split_off(before);
    let drafts = [
        store.revision(fixture.a.revision_id()).unwrap(),
        store.revision(fixture.b.revision_id()).unwrap(),
    ];
    let index = store.rebuild().unwrap();
    Outcome {
        restored,
        retried,
        retry_calls,
        drafts,
        index,
    }
}

fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("litze-replay-{name}"));
    match fs::remove_dir_all(&dir) {
        Err(err) if err.kind() != ErrorKind::NotFound => panic!("{err}"),
        _ => {}
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs only inside the child started by `a_real_lost_release_reply_replays_the_simulation`.
#[test]
fn replay_child() {
    let (Ok(dir), Ok(cut)) = (std::env::var(DIR), std::env::var(CUT)) else {
        return;
    };
    let disk = Disk::open(dir).unwrap();
    let mut store = Store::new(Recorder::new(disk, Some(cut.parse().unwrap())));
    let result = Fixture::new().run(&mut store);
    println!("{ACK} {result:?}");
}

#[test]
fn a_real_lost_release_reply_replays_the_simulation() {
    let fixture = Fixture::new();

    // The simulated trace of a complete run.
    let world = World::shared();
    let expected = fixture
        .run(&mut Store::new(Sim::open(&world)))
        .expect("the script succeeds");
    let trace = world.borrow().calls.clone();
    let cut = trace.len();
    assert_eq!(
        trace.last().map(String::as_str),
        Some("sync_dir"),
        "{trace:?}"
    );
    let install = trace
        .iter()
        .rposition(|call| call.starts_with("install(release-"))
        .expect("publish installs the release");
    assert!(
        trace
            .get(install + 1..)
            .is_some_and(|rest| !rest.iter().any(|c| c.starts_with("install("))),
        "the release is the last install: {trace:?}"
    );

    // Lose the reply in the simulation, then reboot and retry.
    let world = World::shared();
    world.borrow_mut().arm(cut - 1, Fault::CrashAfter);
    let lost = fixture.run(&mut Store::new(Sim::open(&world)));
    assert!(lost.is_err(), "the lost reply was acknowledged");
    assert_eq!(world.borrow_mut().take_fired(), Some(Fault::CrashAfter));
    assert_eq!(world.borrow().calls, trace, "the crash run diverged");
    world.borrow_mut().reboot(Reboot::Lose);
    let simulated = outcome(
        &fixture,
        &mut Store::new(Sim::open(&world)),
        expected.candidate,
        |_| world.borrow().calls.clone(),
    );

    // Replay the same script over the real driver in a child process.
    let dir = fresh("lost-release");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "replay::replay_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIR, &dir)
        .env(CUT, cut.to_string())
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(EXIT), "{stdout}");
    assert!(!stdout.contains(ACK), "the child saw the reply: {stdout}");
    let replayed: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.split_once(CALL).map(|(_, call)| call))
        .collect();
    assert_eq!(replayed, trace, "disk and simulation made different calls");

    let mut store = Store::new(Recorder::new(Disk::open(&dir).unwrap(), None));
    let real = outcome(&fixture, &mut store, expected.candidate, |store| {
        store.backend_mut().calls.borrow().clone()
    });
    assert_eq!(real, simulated);

    // Both agree with the fixture, not only with each other.
    assert_eq!(real.retried, expected);
    assert_eq!(real.restored.0, expected);
    assert_eq!(real.restored.1.tree_id(), expected.tree);
    assert_eq!(real.drafts, [fixture.a.clone(), fixture.b.clone()]);
    assert_eq!(expected.decisions, [fixture.choice.id()]);
    assert_eq!(fixture.choice.chosen(), fixture.a.revision_id());
    assert_eq!(real.index.releases, [expected.candidate]);
    fs::remove_dir_all(&dir).unwrap();
}
