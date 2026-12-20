//! End-to-end replication between independent disk stores over loopback TCP,
//! including cut connections and a server process that dies before its reply.
//!
//! Wire details are never hardcoded: cut points come from byte counts of a
//! clean run over identical stores. Every socket carries a deadline, so a
//! stuck peer fails the test instead of hanging it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    missing_docs
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use litze::{Change, Check, ComposeError, Resolution, Snapshot, compose, compose_with};
use litze_store::{Disk, RecordKey, Release, Store};
use litze_sync::{Error, Stats, serve, sync};

const DEADLINE: Duration = Duration::from_secs(10);
const CRASH_EXIT: i32 = 87;
const SERVE_DIR: &str = "LITZE_SYNC_SERVE_DIR";
const SERVE_CUT: &str = "LITZE_SYNC_SERVE_CUT";

type Disks = Store<Disk>;

/// A fresh, empty directory under Cargo's per-target scratch space.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("litze-sync-{name}"));
    match fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => panic!("{err}"),
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path) -> Disks {
    Store::new(Disk::open(dir).unwrap())
}

/// Copies a flat store directory into a fresh one.
fn copy(from: &Path, name: &str) -> PathBuf {
    let to = fresh(name);
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
    to
}

/// Every file name and its bytes, to prove a retry changes nothing.
fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn inventory(store: &mut Disks) -> BTreeSet<RecordKey> {
    let keys = store.inventory().unwrap();
    let set: BTreeSet<_> = keys.iter().copied().collect();
    assert_eq!(
        set.iter().copied().collect::<Vec<_>>(),
        keys,
        "sorted, unique"
    );
    set
}

/// Total encoded payload of `keys` in `store`.
fn payload(store: &Disks, keys: &BTreeSet<RecordKey>) -> u64 {
    keys.iter()
        .map(|&key| u64::try_from(store.export_record(key).unwrap().len()).unwrap())
        .sum()
}

/// Two offline drafts that disagree on `a.txt`, and a decision for `left`.
struct Fixture {
    base: Snapshot,
    left: Change,
    right: Change,
    decision: Resolution,
}

impl Fixture {
    fn new() -> Self {
        let base = Snapshot::new([("a.txt", "a\n"), ("b.txt", "b\n")]);
        let draft = |name: &str| {
            let mut workspace = base.fork(name);
            workspace.write("a.txt", format!("{name}\n"));
            workspace.change()
        };
        let (left, right) = (draft("left"), draft("right"));
        let Err(ComposeError::Conflicts(conflicts)) =
            compose(&base, &[left.clone(), right.clone()])
        else {
            panic!("drafts must conflict");
        };
        let decision = conflicts.first().unwrap().choose("left").unwrap();
        Self {
            base,
            left,
            right,
            decision,
        }
    }

    fn candidate(&self) -> litze::Candidate {
        compose_with(
            &self.base,
            &[self.left.clone(), self.right.clone()],
            std::slice::from_ref(&self.decision),
        )
        .unwrap()
    }

    /// A store holding the base and one offline draft.
    fn store(&self, name: &str, draft: &Change) -> (PathBuf, Disks) {
        let dir = fresh(name);
        let mut store = open(&dir);
        store.put_snapshot(&self.base).unwrap();
        store.put_revision(draft).unwrap();
        (dir, store)
    }

    /// Resolves and publishes on `store`, as a trusted peer would.
    fn publish(&self, store: &mut Disks) -> Release {
        store.put_decision(&self.decision).unwrap();
        let candidate = self.candidate();
        let checks = [
            Check::new("build", |_| Ok(())),
            Check::new("test", |_| Ok(())),
        ];
        let checked = candidate.check(&[&checks[0], &checks[1]]);
        let release = store
            .publish(
                &checked,
                self.base.tree_id(),
                &[self.left.revision_id(), self.right.revision_id()],
                &[self.decision.id()],
            )
            .unwrap();
        assert_eq!(release.evidence, checked.evidence_id());
        release
    }

    /// `store` holds the exact release, its evidence, the chosen decision
    /// and both drafts, and nothing else releases the candidate.
    fn assert_replicated(&self, store: &mut Disks, release: &Release) {
        assert_eq!(&store.release(release.candidate).unwrap(), release);
        assert_eq!(store.decision(self.decision.id()).unwrap(), self.decision);
        assert_eq!(store.revision(self.left.revision_id()).unwrap(), self.left);
        assert_eq!(
            store.revision(self.right.revision_id()).unwrap(),
            self.right
        );
        assert_eq!(release.decisions, vec![self.decision.id()]);
        let (_, files) = store.restore(release.candidate).unwrap();
        assert_eq!(files, self.candidate().materialize());
        let releases: Vec<_> = inventory(store)
            .into_iter()
            .filter(|key| matches!(key, RecordKey::Release { .. }))
            .collect();
        assert_eq!(
            releases,
            vec![RecordKey::Release {
                candidate: release.candidate,
                evidence: release.evidence,
            }]
        );
    }
}

/// What a [`Tap`] does when a write would pass its byte limit.
#[derive(Clone, Copy)]
enum Cut {
    /// Deliver the allowed prefix, close the socket and fail the write.
    Fail,
    /// Deliver the allowed prefix and end the process.
    Exit,
}

/// A deadline-bound TCP stream that counts and optionally cuts outbound bytes.
struct Tap {
    inner: TcpStream,
    written: u64,
    limit: Option<u64>,
    cut: Cut,
}

impl Tap {
    fn new(inner: TcpStream, limit: Option<u64>, cut: Cut) -> Self {
        inner.set_nodelay(true).unwrap();
        inner.set_read_timeout(Some(DEADLINE)).unwrap();
        inner.set_write_timeout(Some(DEADLINE)).unwrap();
        Self {
            inner,
            written: 0,
            limit,
            cut,
        }
    }
}

impl Read for Tap {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for Tap {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(limit) = self.limit {
            let room = usize::try_from(limit.saturating_sub(self.written)).unwrap();
            if buf.len() > room {
                self.inner.write_all(&buf[..room])?;
                self.inner.flush()?;
                self.written = limit;
                match self.cut {
                    Cut::Fail => {
                        // The peer may already be gone; the cut stands either way.
                        let _ = self.inner.shutdown(Shutdown::Both);
                        return Err(io::Error::new(ErrorKind::ConnectionAborted, "cut"));
                    }
                    Cut::Exit => std::process::exit(CRASH_EXIT),
                }
            }
        }
        let written = self.inner.write(buf)?;
        self.written += u64::try_from(written).unwrap();
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Session {
    client: Result<Stats, Error>,
    server: Result<Stats, Error>,
    client_bytes: u64,
    server_bytes: u64,
}

/// One clean session over loopback with the server on its own thread.
fn exchange(client: &mut Disks, server: &mut Disks) -> Session {
    exchange_counted(client, server, None)
}

/// One session whose client stops writing after `client_cut` bytes.
fn exchange_counted(client: &mut Disks, server: &mut Disks, client_cut: Option<u64>) -> Session {
    exchange_with_cuts(client, server, client_cut, None)
}

fn exchange_with_cuts(
    client: &mut Disks,
    server: &mut Disks,
    client_cut: Option<u64>,
    server_cut: Option<u64>,
) -> Session {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::scope(|scope| {
        let server_thread = scope.spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut accepted = Tap::new(stream, server_cut, Cut::Fail);
            let result = serve(server, &mut accepted);
            (result, accepted.written)
        });
        let mut tap = Tap::new(TcpStream::connect(addr).unwrap(), client_cut, Cut::Fail);
        let client = sync(client, &mut tap);
        let client_bytes = tap.written;
        drop(tap);
        let (server, server_bytes) = server_thread.join().unwrap();
        Session {
            client,
            server,
            client_bytes,
            server_bytes,
        }
    })
}

/// Divergent offline drafts meet in either delivery order, a release made
/// on one side reaches the other, and a repeated sync is a no-op.
fn delivery_order(name: &str, left_is_client: bool) -> BTreeMap<String, Vec<u8>> {
    let fx = Fixture::new();
    let (left_dir, mut left) = fx.store(&format!("{name}-left"), &fx.left);
    let (right_dir, mut right) = fx.store(&format!("{name}-right"), &fx.right);
    let session = |left: &mut Disks, right: &mut Disks| {
        let session = if left_is_client {
            exchange(left, right)
        } else {
            exchange(right, left)
        };
        let client = session.client.unwrap();
        let server = session.server.unwrap();
        assert_eq!(client.sent, server.received);
        assert_eq!(client.received, server.sent);
        assert_eq!(client.sent_bytes, server.received_bytes);
        assert_eq!(client.received_bytes, server.sent_bytes);
        if left_is_client {
            (client, server)
        } else {
            (server, client)
        }
    };

    let left_only: BTreeSet<_> = inventory(&mut left)
        .difference(&inventory(&mut right))
        .copied()
        .collect();
    let right_only: BTreeSet<_> = inventory(&mut right)
        .difference(&inventory(&mut left))
        .copied()
        .collect();
    let (from_left, from_right) = (payload(&left, &left_only), payload(&right, &right_only));
    let (l, r) = session(&mut left, &mut right);
    assert_eq!((l.sent, l.received, r.sent, r.received), (1, 1, 1, 1));
    assert_eq!((l.sent_bytes, r.sent_bytes), (from_left, from_right));
    assert_eq!(inventory(&mut left), inventory(&mut right));

    // The right peer resolves and publishes; the release flows to the left
    // as an upload or as a download depending on the order.
    let release = fx.publish(&mut right);
    let (l, r) = session(&mut left, &mut right);
    assert_eq!((l.sent, l.received, r.sent, r.received), (0, 2, 2, 0));
    fx.assert_replicated(&mut left, &release);
    assert_eq!(inventory(&mut left), inventory(&mut right));

    let before = (contents(&left_dir), contents(&right_dir));
    let (l, r) = session(&mut left, &mut right);
    assert_eq!((l, r), (Stats::default(), Stats::default()));
    assert_eq!((contents(&left_dir), contents(&right_dir)), before);
    assert_eq!(before.0, before.1);
    before.0
}

#[test]
fn both_delivery_orders_converge_and_retry_is_a_no_op() {
    let uploaded = delivery_order("order-upload", true);
    let downloaded = delivery_order("order-download", false);
    assert_eq!(uploaded, downloaded, "order does not change the result");
}

/// Client store with the release and server store with only the drafts,
/// as after a first sync of offline work. Returns (client dir, server dir).
fn upload_templates(name: &str) -> (Fixture, Release, PathBuf, PathBuf) {
    let fx = Fixture::new();
    let (client_dir, mut client) = fx.store(&format!("{name}-client"), &fx.left);
    let (server_dir, mut server) = fx.store(&format!("{name}-server"), &fx.right);
    let first = exchange(&mut client, &mut server);
    first.client.unwrap();
    first.server.unwrap();
    let release = fx.publish(&mut client);
    (fx, release, client_dir, server_dir)
}

#[test]
fn interrupted_upload_resumes_with_only_missing_records() {
    let (fx, release, client_tpl, server_tpl) = upload_templates("resume");

    let mut clean_client = open(&copy(&client_tpl, "resume-clean-client"));
    let mut clean_server = open(&copy(&server_tpl, "resume-clean-server"));
    let clean = exchange_counted(&mut clean_client, &mut clean_server, None);
    let stats = clean.client.unwrap();
    assert_eq!((stats.sent, stats.received), (2, 0));
    let total = clean.client_bytes;
    let whole = inventory(&mut clean_client);

    let mut partial_runs = 0;
    let mut last_installed = 0;
    for step in 1..=16_u64 {
        let cut = total * step / 17;
        let client_dir = copy(&client_tpl, "resume-run-client");
        let server_dir = copy(&server_tpl, "resume-run-server");
        let (mut client, mut server) = (open(&client_dir), open(&server_dir));
        let before = inventory(&mut server).len();

        let session = exchange_counted(&mut client, &mut server, Some(cut));
        assert!(session.client.is_err(), "cut {cut} of {total}");
        assert!(session.server.is_err(), "cut {cut} of {total}");

        // Only whole, valid records are visible, each byte-identical.
        server.rebuild().unwrap();
        let held = inventory(&mut server);
        assert!(held.is_subset(&whole), "cut {cut}");
        for &key in &held {
            assert_eq!(
                server.export_record(key).unwrap(),
                client.export_record(key).unwrap()
            );
        }
        let installed = held.len() - before;
        assert!(
            installed >= last_installed,
            "cut {cut}: installs follow the stream"
        );
        last_installed = installed;
        if installed > 0 && before + installed < whole.len() {
            partial_runs += 1;
        }

        let missing: BTreeSet<_> = whole.difference(&held).copied().collect();
        let retry = exchange(&mut client, &mut server);
        let stats = retry.client.unwrap();
        retry.server.unwrap();
        assert_eq!(
            stats.sent,
            u64::try_from(missing.len()).unwrap(),
            "cut {cut}"
        );
        assert_eq!(stats.sent_bytes, payload(&client, &missing), "cut {cut}");
        assert_eq!(stats.received, 0);
        fx.assert_replicated(&mut server, &release);
        assert_eq!(inventory(&mut server), whole);
    }
    assert!(partial_runs > 0, "some cut must leave the upload half done");
}

/// Runs only inside a child started by `lost_reply_after_server_restart`.
#[test]
fn serve_child() {
    let Ok(dir) = std::env::var(SERVE_DIR) else {
        return;
    };
    let cut = std::env::var(SERVE_CUT)
        .ok()
        .map(|cut| cut.parse().unwrap());
    let mut store = open(Path::new(&dir));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("LITZE-PORT {}", listener.local_addr().unwrap().port());
    io::stdout().flush().unwrap();
    let (stream, _) = listener.accept().unwrap();
    let mut tap = Tap::new(stream, cut, Cut::Exit);
    let stats = serve(&mut store, &mut tap).unwrap();
    println!("LITZE-SERVED {} {}", stats.received, stats.sent);
}

/// A server process that is killed with the test if the test fails first.
struct ServerProcess {
    child: Child,
    stdout: BufReader<ChildStdout>,
}

impl ServerProcess {
    fn spawn(dir: &Path, cut: Option<u64>) -> (Self, u16) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "serve_child", "--nocapture", "--test-threads=1"])
            .env(SERVE_DIR, dir)
            .stdout(Stdio::piped());
        if let Some(cut) = cut {
            command.env(SERVE_CUT, cut.to_string());
        }
        let mut child = command.spawn().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut process = Self { child, stdout };
        let port = process.line("LITZE-PORT ").parse().unwrap();
        (process, port)
    }

    /// The rest of the first stdout line containing `marker`.
    fn line(&mut self, marker: &str) -> String {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(self.stdout.read_line(&mut line).unwrap(), 0, "no {marker}");
            if let Some((_, rest)) = line.split_once(marker) {
                return rest.trim().to_string();
            }
        }
    }

    fn wait(mut self) -> (ExitStatus, String) {
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        (self.child.wait().unwrap(), rest)
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn connect(port: u16) -> Tap {
    Tap::new(
        TcpStream::connect(("127.0.0.1", port)).unwrap(),
        None,
        Cut::Fail,
    )
}

#[test]
fn lost_reply_after_server_restart() {
    let (fx, release, client_dir, server_dir) = upload_templates("lost");

    // Calibrate on copies: in an upload-only session the final success
    // frame ends the server's output, so cutting its last byte loses it.
    let mut clean_client = open(&copy(&client_dir, "lost-clean-client"));
    let mut clean_server = open(&copy(&server_dir, "lost-clean-server"));
    let clean = exchange_counted(&mut clean_client, &mut clean_server, None);
    let uploaded = clean.client.unwrap();
    assert_eq!((uploaded.sent, uploaded.received), (2, 0), "upload only");
    clean.server.unwrap();
    assert!(clean.server_bytes > 0);

    let mut client = open(&client_dir);
    let (dying, port) = ServerProcess::spawn(&server_dir, Some(clean.server_bytes - 1));
    assert!(sync(&mut client, &mut connect(port)).is_err(), "reply lost");
    let (crashed, crash_log) = dying.wait();
    assert_eq!(crashed.code(), Some(CRASH_EXIT), "{crash_log}");

    // Before any retry, the dead server had durably installed the release.
    fx.assert_replicated(&mut open(&server_dir), &release);

    let (restarted, port) = ServerProcess::spawn(&server_dir, None);
    let retry = sync(&mut client, &mut connect(port)).unwrap();
    assert_eq!(retry, Stats::default(), "nothing left to send");
    let (status, stdout) = restarted.wait();
    assert!(status.success(), "{stdout}");
    assert!(stdout.contains("LITZE-SERVED 0 0"), "{stdout}");

    let mut server = open(&server_dir);
    fx.assert_replicated(&mut server, &release);
    fx.assert_replicated(&mut client, &release);
    assert_eq!(inventory(&mut server), inventory(&mut client));
    assert_eq!(contents(&server_dir), contents(&client_dir));
}

#[test]
fn three_stores_converge_regardless_of_which_writer_reconnects_first() {
    let run = |prefix: &str, left_first| {
        let fx = Fixture::new();
        let (left_dir, mut left) = fx.store(&format!("{prefix}-a"), &fx.left);
        let (right_dir, mut right) = fx.store(&format!("{prefix}-b"), &fx.right);
        let host = fresh(&format!("{prefix}-reviewer"));
        open(&host).put_snapshot(&fx.base).unwrap();

        // Each writer reconnects separately, even across a server restart.
        let order = if left_first {
            [&mut left, &mut right]
        } else {
            [&mut right, &mut left]
        };
        for writer in order {
            let session = exchange(writer, &mut open(&host));
            assert_eq!(session.client.unwrap().sent, 1);
            assert_eq!(session.server.unwrap().received, 1);
        }
        let mut reviewer = open(&host);
        let drafts = [
            reviewer.revision(fx.left.revision_id()).unwrap(),
            reviewer.revision(fx.right.revision_id()).unwrap(),
        ];
        let Err(ComposeError::Conflicts(conflicts)) = compose(&fx.base, &drafts) else {
            panic!("both versions must reach review")
        };
        assert_eq!(conflicts[0].choose("left").unwrap(), fx.decision);
        let release = fx.publish(&mut reviewer);

        for writer in [&mut left, &mut right] {
            let session = exchange(writer, &mut reviewer);
            assert_eq!(session.client.unwrap().sent, 0);
            session.server.unwrap();
            fx.assert_replicated(writer, &release);
        }
        let result = contents(&host);
        assert_eq!(contents(&left_dir), result);
        assert_eq!(contents(&right_dir), result);
        result
    };
    assert_eq!(run("first-a", true), run("first-b", false));
}

#[test]
fn competing_evidence_blocks_even_unrelated_drafts() {
    let (fx, release, left, right) = upload_templates("competing");
    let (mut client, mut server) = (open(&left), open(&right));
    server.put_decision(&fx.decision).unwrap();
    let candidate = fx.candidate();
    let build = Check::new("build", |_| Ok(()));
    let other = server
        .publish(
            &candidate.check(&[&build]),
            fx.base.tree_id(),
            &[fx.left.revision_id(), fx.right.revision_id()],
            &[fx.decision.id()],
        )
        .unwrap();
    assert_eq!(release.candidate, other.candidate);
    assert_ne!(release.evidence, other.evidence);
    for (store, name) in [(&mut client, "extra-left"), (&mut server, "extra-right")] {
        let mut draft = fx.base.fork(name);
        draft.write(name, "unrelated");
        store.put_revision(&draft.change()).unwrap();
    }
    let before = (contents(&left), contents(&right));
    let attempt = exchange(&mut client, &mut server);
    for result in [attempt.client, attempt.server] {
        assert!(
            matches!(result, Err(Error::ReleaseConflict{candidate,..}) if candidate == release.candidate)
        );
    }
    assert_eq!((contents(&left), contents(&right)), before);
}

#[test]
fn interrupted_download_keeps_the_upload_and_only_retries_the_missing_release() {
    let (fx, release, server_dir, client_dir) = upload_templates("download");
    let mut draft = fx.base.fork("offline");
    draft.write("notes", "from the client");
    let extra = draft.change();
    open(&client_dir).put_revision(&extra).unwrap();
    let clean = exchange(
        &mut open(&copy(&client_dir, "download-clean-client")),
        &mut open(&copy(&server_dir, "download-clean-server")),
    );
    let stats = clean.client.unwrap();
    assert_eq!((stats.sent, stats.received), (1, 2));
    // Cut halfway through the last payload, after the decision and the upload receipt.
    let key = RecordKey::Release {
        candidate: release.candidate,
        evidence: release.evidence,
    };
    let size = u64::try_from(open(&server_dir).export_record(key).unwrap().len()).unwrap();
    let attempt = exchange_with_cuts(
        &mut open(&client_dir),
        &mut open(&server_dir),
        None,
        Some(clean.server_bytes - size / 2),
    );
    assert!(attempt.client.is_err() && attempt.server.is_err());
    let (mut client, mut server) = (open(&client_dir), open(&server_dir));
    assert_eq!(server.revision(extra.revision_id()).unwrap(), extra);
    assert_eq!(client.rebuild().unwrap().releases, Vec::new());
    assert_eq!(client.decision(fx.decision.id()).unwrap(), fx.decision);
    let mut expected = contents(&server_dir);
    assert!(
        expected
            .remove(&format!("release-{}", release.candidate))
            .is_some()
    );
    assert_eq!(contents(&client_dir), expected);
    let retry = exchange(&mut client, &mut server);
    let stats = retry.client.unwrap();
    assert_eq!(
        (stats.sent, stats.received, stats.received_bytes),
        (0, 1, size)
    );
    assert_eq!(retry.server.unwrap().sent, 1);
    fx.assert_replicated(&mut client, &release);
    assert_eq!(contents(&client_dir), contents(&server_dir));
}
