//! All session access goes through the CLI. A confirmation binds to the full
//! identity in the status response, even if a session directory is replaced.
#[path = "../../src/cli/team/report.rs"]
mod report;
pub use report::*;

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const USAGE: &str = "Usage: litze-desktop [SESSION] [--snap PNG]\n       litze-desktop start SESSION AGENT...\n       litze-desktop --version\nRun start from the Git project root. Set LITZE_BIN to choose the litze executable.";

#[derive(Clone, Debug)]
pub struct Client {
    bin: PathBuf,
    session: PathBuf,
    repo: PathBuf,
    identity: String,
    pub initial: Option<Status>,
}

fn binary() -> Result<PathBuf, String> {
    if let Some(bin) = env::var_os("LITZE_BIN") {
        let path = PathBuf::from(bin);
        if !path.is_file() {
            return Err("LITZE_BIN must point to a litze executable".into());
        }
        return path.canonicalize().map_err(|e| e.to_string());
    }
    let sibling = env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("litze");
    Ok(if sibling.is_file() {
        sibling
    } else {
        PathBuf::from("litze")
    })
}

fn invoke(cmd: &mut Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).output().map_err(|e| {
        format!(
            "Cannot run {}. Set LITZE_BIN to the built CLI. {e}",
            cmd.get_program().to_string_lossy()
        )
    })
}

fn check(output: Output) -> Result<Vec<u8>, String> {
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(if error.trim().is_empty() {
            format!("litze stopped with {}", output.status)
        } else {
            error.trim().to_owned()
        });
    }
    Ok(output.stdout)
}

fn read_status(bin: &Path, session: &Path) -> Result<Status, String> {
    let output = invoke(Command::new(bin).args(["status", "--json"]).arg(session))?;
    // A partial scan provides structured per-agent and per-review errors.
    let parsed = serde_json::from_slice::<Status>(&output.stdout);
    if !output.status.success()
        && !(output.status.code() == Some(1)
            && parsed.as_ref().is_ok_and(|s| {
                s.agents.iter().any(|a| a.error.is_some())
                    || s.reviews.iter().any(|r| r.error.is_some())
            }))
    {
        check(output)?;
    }
    let report = parsed
        .map_err(|e| format!("Cannot read session status. Use the CLI from this checkout. {e}"))?;
    if report.version != VERSION || Path::new(&report.session) != session {
        return Err(
            "The CLI returned an incompatible session. Reopen with the matching build.".into(),
        );
    }
    Ok(report)
}

impl Client {
    pub fn new(session: PathBuf) -> Result<Self, String> {
        let bin = binary()?;
        let session = session
            .canonicalize()
            .map_err(|e| format!("{}: {e}", session.display()))?;
        let status = read_status(&bin, &session)?;
        Ok(Self {
            bin,
            session,
            repo: (&status.repo).into(),
            identity: status.identity.clone(),
            initial: Some(status),
        })
    }

    pub fn path(&self) -> &Path {
        &self.session
    }

    pub fn status(&self) -> Result<Status, String> {
        let status = read_status(&self.bin, &self.session)?;
        if status.identity != self.identity {
            return Err("This session has been replaced. Reopen it before continuing.".into());
        }
        Ok(status)
    }

    fn command(&self, name: &str, review: &str) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.arg(name)
            .arg(&self.session)
            .arg(review)
            .env("LITZE_SESSION_ID", &self.identity);
        cmd
    }

    pub fn freeze(
        &self,
        review: &str,
        agents: &[String],
        borrow: Option<&[String; 3]>,
    ) -> Result<(), String> {
        let mut cmd = self.command("try", review);
        cmd.args(agents);
        if let Some(paths) = borrow {
            cmd.current_dir(&self.repo).arg("--from").args(paths);
        }
        check(invoke(&mut cmd)?)?;
        Ok(())
    }

    pub fn advance(&self, next: &str, after: &[String]) -> Result<Self, String> {
        let dest = self.session.with_file_name(next);
        let mut cmd = Command::new(&self.bin);
        cmd.current_dir(&self.repo)
            .env("LITZE_SESSION_ID", &self.identity)
            .arg("advance")
            .arg(&self.session)
            .arg(&dest);
        for name in after {
            cmd.arg("--after").arg(name);
        }
        check(invoke(&mut cmd)?)?;
        Self::new(dest)
    }

    pub fn diff(&self, review: &str, id: &str) -> Result<String, String> {
        use std::io::Read;
        const MAX: u64 = 8 * 1024 * 1024;
        let mut child = self
            .command("diff", review)
            .args(["--identity", id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        // Drain diagnostics concurrently. Closing stdout stops an oversized patch.
        let mut stderr = child.stderr.take().ok_or("Missing error stream")?;
        let diagnostics = std::thread::spawn(move || {
            let mut msg = Vec::new();
            let _ = stderr.read_to_end(&mut msg);
            msg
        });
        let read = child
            .stdout
            .take()
            .ok_or("Missing patch stream")?
            .take(MAX + 1)
            .read_to_end(&mut bytes);
        let exit = child.wait().map_err(|e| e.to_string())?;
        let stderr = diagnostics.join().map_err(|_| "Cannot read CLI errors")?;
        read.map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX || bytes.split(|b| *b == b'\n').count() > 100_000 {
            return Err("Patch exceeds the desktop limit (8 MiB or 100,000 lines). Use litze diff in the terminal.".into());
        }
        if !exit.success() {
            return Err(String::from_utf8_lossy(&stderr).trim().to_string());
        }

        String::from_utf8(bytes).map_err(|_| {
            "This patch contains non-UTF-8 text. Inspect it using litze diff in the terminal."
                .into()
        })
    }

    fn write(&self, action: &str, review: &str, id: &str) -> Result<(), String> {
        check(invoke(
            self.command(action, review)
                .current_dir(&self.repo)
                .args(["--identity", id]),
        )?)?;
        Ok(())
    }

    pub fn apply(&self, review: &str, id: &str) -> Result<(), String> {
        self.write("apply", review, id)
    }

    pub fn recover(&self, review: &str, id: &str) -> Result<(), String> {
        self.write("recover", review, id)
    }
}

pub fn launch() -> Result<(Client, Option<PathBuf>), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let (session, snap) = match words.as_slice() {
        ["--help" | "-h"] => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        ["start", session, agents @ ..] if !agents.is_empty() => {
            check(invoke(
                Command::new(binary()?)
                    .arg("start")
                    .arg(session)
                    .args(agents),
            )?)?;
            (*session, None)
        }
        [session, "--snap", path] => (*session, Some(PathBuf::from(path))),
        [session] => (*session, None),
        _ => return Err(USAGE.to_owned()),
    };
    Ok((Client::new(session.into())?, snap))
}

/// Resolve a prospective path before changing the child's working directory.
/// Opening an existing session always checks the CLI's actual reply.
pub fn prepare(repo: Option<&Path>, session: &Path, agents: &[String]) -> Result<PathBuf, String> {
    if session.as_os_str().is_empty() {
        return Err("Choose a session directory.".into());
    }
    let path = std::path::absolute(session).map_err(|e| e.to_string())?;
    if let Some(repo) = repo {
        if repo.as_os_str().is_empty() || agents.is_empty() {
            return Err("Choose a Git project and at least one agent.".into());
        }
        check(invoke(
            Command::new(binary()?)
                .current_dir(repo)
                .arg("start")
                .arg(&path)
                .args(agents),
        )?)?;
        path.canonicalize().map_err(|e| e.to_string())
    } else {
        Ok(Client::new(path)?.session)
    }
}
