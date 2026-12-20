//! Measure one sync session over 100,000 files on real disk stores.
//!
//! Build in release mode, then run one of:
//!
//! - `scale_sync`: the client, with a peer started from this binary over
//!   child pipes.
//! - `scale_sync ssh ALIAS`: the client, with `scale_sync serve` started on
//!   the configured SSH host alias. The peer must have `scale_sync` on its
//!   `PATH`. SSH runs in batch mode with strict host keys, no TTY, no
//!   forwarding and no connection sharing.
//! - `scale_sync serve`: the peer, speaking on stdin and stdout.
//!
//! Each side keeps its store in a fresh private directory under `scratch/`
//! in its working directory and removes it when the session ends, also on
//! failure. One process pair runs one session of three phases:
//!
//! 1. `initial`: the client sends the fixture snapshot to the empty peer.
//! 2. `both`: each side drafted one independent one-file revision, and the
//!    exchange moves one in each direction.
//! 3. `retry`: the same exchange again moves nothing.
//!
//! Each phase is timed once, without warmup, around `litze_sync::sync` on
//! the client. Control frames before and after each phase keep fixture
//! generation, drafting, SSH setup and verification outside the timers.
//! Both sides check the record counts, the payload totals, both drafts and
//! identical rebuilt inventories. The client prints one JSON line.

#[path = "../../../examples/support/large.rs"]
mod large;

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use litze::{Change, Snapshot};
use litze_store::{Disk, RecordKey, Store};
use litze_sync::{Stats, serve, sync};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const WORKLOAD: &str = "scale_sync";
/// Version of the control frames around the sync sessions.
const CONTROL_VERSION: u64 = 1;
/// Largest accepted control frame.
const MAX_CONTROL: usize = 64 * 1024;
/// Fixture files each side edits. The fixture needs at least three files.
const CLIENT_EDIT: usize = 1;
const SERVER_EDIT: usize = 2;
const MIN_FILES: usize = 3;
const MAX_ALIAS: usize = 64;
const USAGE: &str = "usage: scale_sync [ssh ALIAS | serve] (release builds only)";

/// The phases in order, with the records the client sends and receives.
const PHASES: [(&str, u64, u64); 3] = [("initial", 1, 0), ("both", 1, 1), ("retry", 0, 0)];

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Pipe,
    Ssh(String),
    Serve,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("scale_sync: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = parse(&args)?;
    if cfg!(debug_assertions) {
        return Err(USAGE.into());
    }
    let scratch = Path::new("scratch");
    match mode {
        Mode::Serve => serve_session(
            &mut Duplex(io::stdin().lock(), io::stdout().lock()),
            scratch,
        ),
        Mode::Pipe => {
            let mut peer = Command::new(std::env::current_exe()?);
            peer.arg("serve");
            exchange(&mut peer, "pipe", scratch)
        }
        Mode::Ssh(alias) => exchange(&mut ssh(&alias), "ssh", scratch),
    }
}

fn parse(args: &[String]) -> Result<Mode> {
    match args {
        [] => Ok(Mode::Pipe),
        [cmd] if cmd == "serve" => Ok(Mode::Serve),
        [cmd, alias] if cmd == "ssh" && valid_alias(alias) => Ok(Mode::Ssh(alias.clone())),
        [cmd, _] if cmd == "ssh" => Err(
            "expected a configured SSH host alias: letters, digits, dot, underscore or hyphen"
                .into(),
        ),
        _ => Err(USAGE.into()),
    }
}

/// A host alias from the SSH configuration. No user, port, option or shell
/// syntax can pass.
fn valid_alias(alias: &str) -> bool {
    alias.len() <= MAX_ALIAS
        && alias
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Runs the fixed peer command on `alias`. Only the alias varies.
fn ssh(alias: &str) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-T",
        "-x",
        "-a",
        "-e",
        "none",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=30",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=4",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "RequestTTY=no",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ForwardX11=no",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-o",
        "PermitLocalCommand=no",
        "--",
        alias,
        "scale_sync",
        "serve",
    ]);
    cmd
}

/// Starts the peer, runs the client and requires a clean peer exit.
fn exchange(peer: &mut Command, transport: &str, scratch: &Path) -> Result<()> {
    let start = Instant::now();
    let mut child = peer
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    // Both pipe ends close before the wait, so a failed client never
    // leaves the peer blocked. The peer then cleans up and exits.
    let result = match (child.stdout.take(), child.stdin.take()) {
        (Some(reader), Some(writer)) => {
            client(&mut Duplex(reader, writer), scratch, large::FILES, start)
        }
        _ => Err("peer pipes are missing".into()),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("peer did not exit after session ended".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let report = result?;
    if !exit.success() {
        return Err(format!("peer exited with {exit}").into());
    }
    println!("{}", report.to_json(transport));
    Ok(())
}

struct Duplex<R, W>(R, W);

impl<R: Read, W> Read for Duplex<R, W> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R, W: Write> Write for Duplex<R, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.1.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.1.flush()
    }
}

/// A fresh private store directory, removed on drop.
struct Private(PathBuf, bool);

impl Private {
    fn new(scratch: &Path, role: &str) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(scratch).map_err(|e| format!("create the scratch directory: {e}"))?;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = scratch.join(format!(
            "scale-sync-{role}-{}-{nanos}-{nonce}",
            std::process::id()
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("create a private {role} directory: {e}"))?;
        Ok(Self(dir, false))
    }

    fn remove(mut self) -> io::Result<()> {
        fs::remove_dir_all(&self.0)?;
        self.1 = true;
        Ok(())
    }

    fn open(&self) -> Result<Store<Disk>> {
        Ok(Store::new(Disk::open(&self.0)?))
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        if self.1 {
            return;
        }
        if let Err(err) = fs::remove_dir_all(&self.0) {
            eprintln!("scale_sync: could not remove a private directory ({err})");
        }
    }
}

/// One length-prefixed JSON frame. Both sides read exactly the announced
/// bytes, so no sync frame is read ahead or dropped.
fn send(stream: &mut impl Write, message: &Value) -> Result<()> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_CONTROL {
        return Err("control frame too large".into());
    }
    stream.write_all(&u32::try_from(body.len())?.to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn recv(stream: &mut impl Read, kind: &str) -> Result<Value> {
    let mut len = [0_u8; 4];
    stream
        .read_exact(&mut len)
        .map_err(|e| format!("waiting for {kind}: {e}"))?;
    let len = usize::try_from(u32::from_be_bytes(len))?;
    if len > MAX_CONTROL {
        return Err(format!("{kind} frame of {len} bytes exceeds {MAX_CONTROL}").into());
    }
    let mut body = vec![0_u8; len];
    stream
        .read_exact(&mut body)
        .map_err(|e| format!("reading {kind}: {e}"))?;
    let message: Value = serde_json::from_slice(&body)?;
    if message.get("msg").and_then(Value::as_str) != Some(kind) {
        return Err(format!("expected {kind}, received {message}").into());
    }
    Ok(message)
}

fn field<'a>(message: &'a Value, name: &str) -> Result<&'a Value> {
    message
        .get(name)
        .ok_or_else(|| format!("control frame lacks {name}").into())
}

fn number(message: &Value, name: &str) -> Result<u64> {
    field(message, name)?
        .as_u64()
        .ok_or_else(|| format!("{name} is not a count").into())
}

fn text<'a>(message: &'a Value, name: &str) -> Result<&'a str> {
    field(message, name)?
        .as_str()
        .ok_or_else(|| format!("{name} is not text").into())
}

fn stats_json(stats: Stats) -> Value {
    json!({
        "sent": stats.sent,
        "received": stats.received,
        "sent_bytes": stats.sent_bytes,
        "received_bytes": stats.received_bytes,
    })
}

fn stats_from(message: &Value) -> Result<Stats> {
    let stats = field(message, "stats")?;
    Ok(Stats {
        sent: number(stats, "sent")?,
        received: number(stats, "received")?,
        sent_bytes: number(stats, "sent_bytes")?,
        received_bytes: number(stats, "received_bytes")?,
    })
}

/// 1,024 bytes that differ from every fixture blob.
fn edit_content(side: &str) -> String {
    format!("{:-<1024}", format!("scale_sync {side} edit "))
}

/// The client's and the server's draft, in that order.
fn drafts(base: &Snapshot) -> [Change; 2] {
    [("client", CLIENT_EDIT), ("server", SERVER_EDIT)].map(|(side, i)| {
        let mut work = base.fork(format!("scale-sync-{side}"));
        work.write(large::path(i), edit_content(side));
        work.change()
    })
}

/// Checks a store holds exactly `base` and `revisions` and returns its
/// inventory.
fn verify(
    store: &mut Store<Disk>,
    base: &Snapshot,
    revisions: &[Change],
) -> Result<Vec<RecordKey>> {
    let index = store.rebuild()?;
    if index.snapshots != [base.tree_id()]
        || !index.decisions.is_empty()
        || !index.releases.is_empty()
        || index.revisions.len() != revisions.len()
    {
        return Err(format!("unexpected store contents {index:?}").into());
    }
    for &id in &index.revisions {
        let change = store.revision(id)?;
        if !revisions.contains(&change) {
            return Err(format!("unexpected revision {}", change.name()).into());
        }
    }
    let inventory = store.inventory()?;
    let mut expected: Vec<RecordKey> = index
        .revisions
        .iter()
        .map(|&id| RecordKey::Revision(id))
        .collect();
    expected.push(RecordKey::Tree(base.tree_id()));
    expected.sort_unstable();
    let mut sorted = inventory.clone();
    sorted.sort_unstable();
    if sorted != expected {
        return Err("inventory differs from the rebuilt index".into());
    }
    Ok(inventory)
}

/// One timed phase as the client saw it.
struct Phase {
    name: &'static str,
    ns: u128,
    stats: Stats,
}

struct Report {
    startup_ns: u64,
    tree_id: String,
    files: usize,
    records: usize,
    phases: Vec<Phase>,
}

impl Report {
    fn to_json(&self, transport: &str) -> Value {
        json!({
            "workload": WORKLOAD,
            "transport": transport,
            "startup_ns": self.startup_ns,
            "tree_id": self.tree_id,
            "files": self.files,
            "records_per_side": self.records,
            "phases": self.phases.iter().map(|p| json!({
                "phase": p.name,
                "ns": u64::try_from(p.ns).unwrap_or(u64::MAX),
                "sent": p.stats.sent,
                "received": p.stats.received,
                "sent_bytes": p.stats.sent_bytes,
                "received_bytes": p.stats.received_bytes,
            })).collect::<Vec<_>>(),
        })
    }
}

/// The client side of one session over `stream`.
fn client<S: Read + Write>(
    stream: &mut S,
    scratch: &Path,
    files: usize,
    start: Instant,
) -> Result<Report> {
    if !(MIN_FILES..=large::FILES).contains(&files) {
        return Err(format!("the fixture needs {MIN_FILES} to {} files", large::FILES).into());
    }
    let hello = recv(stream, "hello")?;
    if text(&hello, "workload")? != WORKLOAD || number(&hello, "version")? != CONTROL_VERSION {
        return Err(format!("peer is not a matching scale_sync: {hello}").into());
    }
    let startup_ns = u64::try_from(start.elapsed().as_nanos())?;
    let private = Private::new(scratch, "client")?;
    let base = large::snapshot(files);
    let tree = private.open()?.put_snapshot(&base)?;
    let changes = drafts(&base);
    let [mine, theirs] = &changes;

    send(
        stream,
        &json!({ "msg": "plan", "files": files, "tree_id": tree.to_string() }),
    )?;

    let mut phases = Vec::new();
    let mut inventory = Vec::new();
    for (name, sent, received) in PHASES {
        let mut store = private.open()?;
        let expected = if name == "initial" {
            &[][..]
        } else {
            &changes[..]
        };
        if name == "both" {
            store.put_revision(mine)?;
        }
        let ready = recv(stream, "ready")?;
        if text(&ready, "phase")? != name {
            return Err(format!("peer is ready for another phase: {ready}").into());
        }

        let start = Instant::now();
        let stats = sync(&mut store, stream)?;
        let ns = start.elapsed().as_nanos();

        // Wait until the client has finished its last durable import before
        // either side spends CPU or disk bandwidth checking the result.
        send(stream, &json!({ "msg": "verify", "phase": name }))?;
        let report = recv(stream, "report")?;
        let peer = stats_from(&report)?;
        if text(&report, "phase")? != name
            || (stats.sent, stats.received) != (sent, received)
            || (
                peer.sent,
                peer.received,
                peer.sent_bytes,
                peer.received_bytes,
            ) != (
                stats.received,
                stats.sent,
                stats.received_bytes,
                stats.sent_bytes,
            )
        {
            return Err(format!("{name}: transfer {stats:?} against peer {peer:?}").into());
        }
        let payload = |key: Option<RecordKey>| -> Result<u64> {
            Ok(match key {
                Some(key) => u64::try_from(store.export_record(key)?.len())?,
                None => 0,
            })
        };
        let (up, down) = match name {
            "initial" => (Some(RecordKey::Tree(tree)), None),
            "both" => (
                Some(RecordKey::Revision(mine.revision_id())),
                Some(RecordKey::Revision(theirs.revision_id())),
            ),
            _ => (None, None),
        };
        if (stats.sent_bytes, stats.received_bytes) != (payload(up)?, payload(down)?) {
            return Err(format!("{name}: payload totals {stats:?} differ from the records").into());
        }
        let local = verify(&mut store, &base, expected)?;
        if serde_json::to_value(&local)? != *field(&report, "inventory")? {
            return Err(format!("{name}: inventories differ between the sides").into());
        }
        if name == "retry" && local != inventory {
            return Err("the retry changed the inventory".into());
        }
        inventory = local;
        phases.push(Phase { name, ns, stats });
    }
    send(stream, &json!({ "msg": "done" }))?;
    private.remove()?;
    Ok(Report {
        startup_ns,
        tree_id: tree.to_string(),
        files,
        records: inventory.len(),
        phases,
    })
}

/// The peer side of one session over `stream`.
fn serve_session<S: Read + Write>(stream: &mut S, scratch: &Path) -> Result<()> {
    let private = Private::new(scratch, "server")?;
    if !private.open()?.inventory()?.is_empty() {
        return Err("the fresh store is not empty".into());
    }
    send(
        stream,
        &json!({ "msg": "hello", "workload": WORKLOAD, "version": CONTROL_VERSION }),
    )?;
    let plan = recv(stream, "plan")?;
    let files = usize::try_from(number(&plan, "files")?)?;
    if !(MIN_FILES..=large::FILES).contains(&files) {
        return Err(format!("the plan names {files} files").into());
    }
    let tree_id = text(&plan, "tree_id")?.to_owned();

    let mut base = None;
    let mut inventory = Vec::new();
    for (name, received, sent) in PHASES {
        let mut store = private.open()?;
        if name == "both" {
            let [_, mine] = drafts(base.as_ref().ok_or("missing initial tree")?);
            store.put_revision(&mine)?;
        }
        send(stream, &json!({ "msg": "ready", "phase": name }))?;
        let stats = serve(&mut store, stream)?;
        if (stats.sent, stats.received) != (sent, received) {
            return Err(format!("{name}: unexpected transfer {stats:?}").into());
        }
        let barrier = recv(stream, "verify")?;
        if text(&barrier, "phase")? != name {
            return Err("client finished another phase".into());
        }
        if base.is_none() {
            let index = store.rebuild()?;
            let [id] = index.snapshots.as_slice() else {
                return Err(format!("{name}: expected one snapshot in {index:?}").into());
            };
            let snapshot = store.snapshot(*id)?;
            if snapshot.tree_id().to_string() != tree_id || snapshot.len() != files {
                return Err(format!("{name}: the received snapshot differs from the plan").into());
            }
            base = Some(snapshot);
        }
        let Some(base) = &base else {
            return Err("no base snapshot".into());
        };
        let expected = if name == "initial" {
            Vec::new()
        } else {
            drafts(base).to_vec()
        };
        let local = verify(&mut store, base, &expected)?;
        if name == "retry" && local != inventory {
            return Err("the retry changed the inventory".into());
        }
        send(
            stream,
            &json!({
                "msg": "report",
                "phase": name,
                "stats": stats_json(stats),
                "inventory": serde_json::to_value(&local)?,
            }),
        )?;
        inventory = local;
    }
    recv(stream, "done")?;
    let mut rest = [0_u8; 1];
    if stream.read(&mut rest)? != 0 {
        return Err("the client sent bytes after the session".into());
    }
    private.remove()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// A fresh test directory that must be empty again at the end.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Result<Self> {
            let dir = std::env::temp_dir().join(format!(
                "scale-sync-test-{name}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }

        fn is_empty(&self) -> Result<bool> {
            Ok(fs::read_dir(&self.0)?.next().is_none())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn with_peer<T>(
        name: &str,
        peer: impl FnOnce(&mut UnixStream, &Path) -> Result<()> + Send,
        local: impl FnOnce(&mut UnixStream, &Path) -> T,
    ) -> Result<(T, Result<()>)> {
        let scratch = Scratch::new(name)?;
        let (mut a, mut b) = UnixStream::pair()?;
        for socket in [&a, &b] {
            socket.set_read_timeout(Some(Duration::from_secs(15)))?;
            socket.set_write_timeout(Some(Duration::from_secs(15)))?;
        }
        let (local, remote) = std::thread::scope(|scope| {
            let dir = scratch.0.as_path();
            let worker = scope.spawn(move || peer(&mut b, dir));
            let local = local(&mut a, dir);
            drop(a);
            (local, worker.join())
        });
        let remote = remote.map_err(|_| "peer thread panicked")?;
        if !scratch.is_empty()? {
            return Err("a private directory survived the session".into());
        }
        Ok((local, remote))
    }

    #[test]
    fn small_session_moves_the_expected_records_and_cleans_up() -> Result<()> {
        let (report, peer) =
            with_peer("ok", serve_session, |s, d| client(s, d, 12, Instant::now()))?;
        peer?;
        let report = report?;
        assert_eq!(report.tree_id, large::snapshot(12).tree_id().to_string());
        assert_eq!(report.records, 3);
        let moved: Vec<_> = report
            .phases
            .iter()
            .map(|p| (p.name, p.stats.sent, p.stats.received))
            .collect();
        assert_eq!(moved, [("initial", 1, 0), ("both", 1, 1), ("retry", 0, 0)]);
        let bytes: Vec<_> = report
            .phases
            .iter()
            .map(|p| (p.stats.sent_bytes, p.stats.received_bytes))
            .collect();
        let [(initial, 0), (up, down), (0, 0)] = bytes.as_slice() else {
            return Err(format!("unexpected payloads {bytes:?}").into());
        };
        assert!(*initial > 12 * 1024 && up == down && *up > 1024);
        let doc = report.to_json("pipe");
        assert_eq!(doc.get("workload"), Some(&json!(WORKLOAD)));
        assert_eq!(doc.get("transport"), Some(&json!("pipe")));
        assert!(
            !doc.to_string()
                .contains(&std::env::temp_dir().display().to_string())
        );
        Ok(())
    }

    #[test]
    fn client_rejects_too_small_fixtures_before_the_session() -> Result<()> {
        let (local, peer) = with_peer("small", serve_session, |s, d| {
            client(s, d, 2, Instant::now())
        })?;
        assert!(local.is_err());
        assert!(peer.is_err(), "the peer must fail when the client leaves");
        Ok(())
    }

    #[test]
    fn server_rejects_bad_plans_and_cleans_up() -> Result<()> {
        for plan in [
            json!({ "msg": "plan", "files": 2, "tree_id": "x" }),
            json!({ "msg": "plan", "files": large::FILES + 1, "tree_id": "x" }),
            json!({ "msg": "go" }),
        ] {
            let (local, peer) = with_peer("plan", serve_session, |s, _| {
                recv(s, "hello")?;
                send(s, &plan)?;
                recv(s, "ready")
            })?;
            assert!(local.is_err());
            assert!(peer.is_err());
        }
        Ok(())
    }

    #[test]
    fn client_rejects_a_foreign_peer_and_cleans_up() -> Result<()> {
        for hello in [
            json!({ "msg": "hello", "workload": "other", "version": CONTROL_VERSION }),
            json!({ "msg": "hello", "workload": WORKLOAD, "version": 99 }),
            json!({ "msg": "ready" }),
        ] {
            let (local, peer) = with_peer(
                "hello",
                |s, _| send(s, &hello),
                |s, d| client(s, d, 5, Instant::now()),
            )?;
            peer?;
            assert!(local.is_err());
        }
        Ok(())
    }

    #[test]
    fn server_fails_when_the_client_leaves_mid_session() -> Result<()> {
        let (local, peer) = with_peer("leave", serve_session, |s, _| {
            recv(s, "hello")?;
            let tree = large::snapshot(5).tree_id().to_string();
            send(s, &json!({ "msg": "plan", "files": 5, "tree_id": tree }))?;
            recv(s, "ready")
        })?;
        local?;
        assert!(peer.is_err());
        Ok(())
    }

    #[test]
    fn oversized_control_frames_fail_before_allocation() {
        let mut frame = u32::try_from(MAX_CONTROL + 1)
            .unwrap_or(u32::MAX)
            .to_be_bytes()
            .to_vec();
        frame.extend_from_slice(b"{}");
        assert!(recv(&mut frame.as_slice(), "hello").is_err());
        let ok = serde_json::to_vec(&json!({ "msg": "hello" })).unwrap_or_default();
        let mut frame = u32::try_from(ok.len()).unwrap_or(0).to_be_bytes().to_vec();
        frame.extend_from_slice(&ok);
        frame.push(7);
        let mut rest = frame.as_slice();
        assert!(recv(&mut rest, "hello").is_ok());
        assert_eq!(rest, [7], "a control frame must not read ahead");
    }

    #[test]
    fn arguments_accept_only_fixed_modes_and_plain_aliases() {
        let args = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(parse(&args(&[])).ok(), Some(Mode::Pipe));
        assert_eq!(parse(&args(&["serve"])).ok(), Some(Mode::Serve));
        assert_eq!(
            parse(&args(&["ssh", "bench-1.lan"])).ok(),
            Some(Mode::Ssh("bench-1.lan".into()))
        );
        for bad in [
            &["ssh"][..],
            &["ssh", ""],
            &["ssh", "-oProxyCommand=x"],
            &["ssh", "user@host"],
            &["ssh", "host:22"],
            &["ssh", "a b"],
            &["ssh", "host;id"],
            &["ssh", ".hidden"],
            &["ssh", "host", "extra"],
            &["serve", "dir"],
            &["local"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
        assert!(parse(&args(&["ssh", &"a".repeat(MAX_ALIAS + 1)])).is_err());
        let cmd = ssh("bench");
        let words: Vec<_> = cmd.get_args().filter_map(|a| a.to_str()).collect();
        assert_eq!(
            words.get(words.len() - 4..),
            Some(&["--", "bench", "scale_sync", "serve"][..])
        );
        for option in [
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=30",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=4",
            "StrictHostKeyChecking=yes",
            "ControlPath=none",
        ] {
            assert!(words.contains(&option), "{option}");
        }
    }
}
