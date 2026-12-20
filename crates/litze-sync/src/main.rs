//! Run a single trusted store exchange over SSH or local subprocess pipes.

use std::{
    env,
    error::Error,
    io::{self, Read, Write},
    process::{Command, ExitCode, Stdio},
};

use litze_store::{Disk, Store};
use litze_sync::{Stats, serve, sync};

const HELP: &str = "litze-sync exchanges ALL drafts, decisions and releases in both stores.
Use dedicated, trusted directories. Stop other writers during the exchange.

  litze-sync status [--json] DIR
  litze-sync local DIR PEER_DIR
  litze-sync ssh DIR HOST PEER_DIR
  litze-sync serve DIR              (one binary session on stdin/stdout)
  litze-sync version

SSH uses your configured host or user@host and runs litze-sync on the peer.
Both directories must exist. Retry the same command after an interruption.";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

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

fn open(path: &str) -> Result<Store<Disk>> {
    Ok(Store::new(Disk::open(path)?))
}

fn exchange(path: &str, peer: &mut Command) -> Result<Stats> {
    let mut store = open(path)?;
    let mut child = peer.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    // Close both ends even on a protocol error so the peer can exit.
    let result = {
        let reader = child.stdout.take().ok_or("missing peer stdout")?;
        let writer = child.stdin.take().ok_or("missing peer stdin")?;
        sync(&mut store, &mut Duplex(reader, writer))
    };
    let exit = child.wait()?;
    let stats = result?;
    if !exit.success() {
        return Err(format!("peer exited with {exit}").into());
    }
    Ok(stats)
}

fn remote(host: &str, path: &str) -> Result<Command> {
    // OpenSSH sends a shell command string. Restrict its only variable
    // word to plain path characters so it survives remote shell parsing.
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]".contains(&b))
    {
        return Err("expected an SSH host alias or user@host".into());
    }
    if path.is_empty()
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    {
        return Err(
            "use a remote path containing only letters, digits, dot, underscore, slash or hyphen"
                .into(),
        );
    }
    let mut cmd = Command::new("ssh");
    cmd.args(["-T", "--", host, "litze-sync", "serve", path]);
    Ok(cmd)
}

fn run(args: &[String]) -> Result<()> {
    let stats = match args {
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        [cmd] if matches!(cmd.as_str(), "version" | "-V" | "--version") => {
            println!("litze-sync {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [cmd, flag, dir] if cmd == "status" && flag == "--json" => {
            // Validate the whole store before writing, so a corrupt store
            // prints nothing to stdout.
            let index = open(dir)?.rebuild()?;
            // Keep the documented key order: version first, then each list.
            println!(
                "{{\"version\":1,\"snapshots\":{},\"revisions\":{},\"decisions\":{},\"releases\":{}}}",
                serde_json::to_string(&index.snapshots)?,
                serde_json::to_string(&index.revisions)?,
                serde_json::to_string(&index.decisions)?,
                serde_json::to_string(&index.releases)?,
            );
            return Ok(());
        }
        [cmd, dir] if cmd == "status" && dir != "--json" => {
            let index = open(dir)?.rebuild()?;
            println!(
                "Snapshots {} | Revisions {} | Decisions {} | Releases {}",
                index.snapshots.len(),
                index.revisions.len(),
                index.decisions.len(),
                index.releases.len()
            );
            for candidate in index.releases {
                println!("release {candidate}");
            }
            return Ok(());
        }
        [cmd, dir] if cmd == "serve" => {
            serve(
                &mut open(dir)?,
                &mut Duplex(io::stdin().lock(), io::stdout().lock()),
            )?;
            return Ok(());
        }
        [cmd, dir, peer] if cmd == "local" => {
            if std::fs::canonicalize(dir)? == std::fs::canonicalize(peer)? {
                return Err("choose two different store directories".into());
            }
            exchange(dir, Command::new(env::current_exe()?).args(["serve", peer]))?
        }
        [cmd, dir, host, peer] if cmd == "ssh" => exchange(dir, &mut remote(host, peer)?)?,
        _ => return Err(HELP.into()),
    };
    println!(
        "Sent {} records ({} bytes). Received {} records ({} bytes).",
        stats.sent, stats.sent_bytes, stats.received, stats.received_bytes
    );
    Ok(())
}

fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("litze-sync: {error}");
            ExitCode::FAILURE
        }
    }
}
