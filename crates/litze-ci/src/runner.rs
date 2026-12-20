//! Run a plan on a worker and receive the exact tested artifact.
//!
//! A worker is either this process or a host reached over OpenSSH. The SSH
//! worker runs the fixed remote command `litze-ci worker`, which calls
//! [`serve`]. The request is the encoded plan; the response binds the
//! protocol version, the plan identity, the artifact digest and the exact
//! artifact bytes. Failures travel as a non-zero exit with diagnostics on
//! standard error, never on the protocol channel.
//!
//! The only way to obtain a [`Verified`] is [`run`]. There is no API that
//! imports a result from a file or an arbitrary stream: the trust boundary is
//! the live process this crate started, local or over the authenticated SSH
//! connection to the named host.

use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::str::FromStr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{MAX_ARTIFACT, MAX_WIRE, Plan, PlanId, execute};

/// First line of a successful worker response. The version is part of it.
const RESPONSE_MAGIC: &str = "litze-ci worker v1";
/// Longest accepted response header line, including its newline.
const MAX_HEADER: usize = 256;
/// Most diagnostic bytes kept from a worker's standard error.
const MAX_DIAGNOSTICS: usize = 64 * 1024;
/// Longest accepted SSH host alias.
const MAX_ALIAS: usize = 253;
/// The fixed command an SSH worker runs. Callers cannot change it.
const REMOTE_COMMAND: &str = "litze-ci worker";
/// How long a remote worker may take before it is stopped.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(65 * 60);
/// Environment kept for the local `ssh` process: enough to find the
/// configuration and authenticate, nothing that is forwarded as data.
const SSH_ENV: &[&str] = &["HOME", "USER", "LOGNAME", "PATH", "SSH_AUTH_SOCK"];

/// Where a plan runs.
///
/// Written as `local` or `ssh:ALIAS`, where `ALIAS` is a host name or an
/// alias from the operator's SSH configuration: ASCII letters, digits, `.`,
/// `_` and `-`, not starting with `-`. User names, ports and commands belong
/// in the SSH configuration, not here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Worker {
    /// This process.
    Local,
    /// A host reached with OpenSSH, by its configured alias.
    Ssh(String),
}

impl fmt::Display for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::Ssh(alias) => write!(f, "ssh:{alias}"),
        }
    }
}

impl FromStr for Worker {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Self> {
        if text == "local" {
            return Ok(Self::Local);
        }
        let Some(alias) = text.strip_prefix("ssh:") else {
            return Err(invalid(format!(
                "worker {text:?} is not `local` or `ssh:ALIAS`"
            )));
        };
        check_alias(alias)?;
        Ok(Self::Ssh(alias.to_owned()))
    }
}

impl Serialize for Worker {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Worker {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

fn check_alias(alias: &str) -> io::Result<()> {
    if alias.is_empty() {
        return Err(invalid("SSH worker alias is empty; write `ssh:ALIAS`"));
    }
    if alias.len() > MAX_ALIAS {
        return Err(invalid(format!(
            "SSH worker alias is longer than {MAX_ALIAS} characters"
        )));
    }
    if alias.starts_with('-') {
        return Err(invalid(format!(
            "SSH worker alias {alias:?} starts with `-`"
        )));
    }
    if let Some(bad) = alias
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        return Err(invalid(format!(
            "SSH worker alias {alias:?} contains {bad:?}; use a host alias from your SSH \
             configuration (ASCII letters, digits, `.`, `_`, `-`)"
        )));
    }
    Ok(())
}

/// An artifact that passed a plan's recipe on a worker.
///
/// Only [`run`] creates it, and it cannot be deserialized.
pub struct Verified {
    plan: PlanId,
    worker: Worker,
    artifact: litze::BlobId,
    bytes: Vec<u8>,
}

impl Verified {
    /// The plan that was run.
    #[must_use]
    pub fn plan(&self) -> PlanId {
        self.plan
    }

    /// The worker that ran it.
    #[must_use]
    pub fn worker(&self) -> &Worker {
        &self.worker
    }

    /// The digest of the tested bytes.
    #[must_use]
    pub fn artifact(&self) -> litze::BlobId {
        self.artifact
    }

    /// The exact tested bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for Verified {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Verified")
            .field("plan", &self.plan)
            .field("worker", &self.worker)
            .field("artifact", &self.artifact)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// Runs `plan` on `worker` and returns the exact bytes that passed.
///
/// # Errors
///
/// Fails when the recipe fails, when `ssh` cannot be started or exits
/// unsuccessfully, or when the worker's response is malformed, truncated,
/// oversized, of another protocol version, for another plan or does not
/// match its digest.
pub fn run(plan: &Plan, worker: &Worker) -> io::Result<Verified> {
    let bytes = match worker {
        Worker::Local => {
            let bytes = execute(plan)?;
            check_artifact(&bytes)?;
            bytes
        }
        Worker::Ssh(alias) => {
            check_alias(alias)?;
            let request = plan.encode()?;
            check_request(&request)?;
            let output = exchange(&mut ssh_command(alias), &request, REMOTE_TIMEOUT)
                .map_err(|error| context(&error, &format!("SSH worker {alias}")))?;
            decode_response(&output, plan.id())
                .map_err(|error| context(&error, &format!("SSH worker {alias}")))?
        }
    };
    Ok(Verified {
        plan: plan.id(),
        worker: worker.clone(),
        artifact: litze::BlobId::of(&bytes),
        bytes,
    })
}

/// Serves one worker request: reads an encoded plan until end of input,
/// runs it and writes the response.
///
/// This is what `litze-ci worker` runs on an SSH worker. On failure nothing
/// is written to `output`; the caller reports the error on standard error
/// and exits unsuccessfully.
///
/// # Errors
///
/// Fails when the request is oversized or not a valid plan, when the recipe
/// fails, or when writing the response fails.
pub fn serve(input: impl Read, mut output: impl Write) -> io::Result<()> {
    let request = read_bounded(input, MAX_WIRE, "worker request")?;
    let plan = Plan::decode(&request)?;
    let bytes = execute(&plan)?;
    check_artifact(&bytes)?;
    output.write_all(&encode_response(plan.id(), &bytes))?;
    output.flush()
}

fn check_request(request: &[u8]) -> io::Result<()> {
    if request.len() > MAX_WIRE {
        return Err(invalid(format!(
            "encoded plan is {} bytes, more than the {MAX_WIRE}-byte limit",
            request.len()
        )));
    }
    Ok(())
}

fn check_artifact(bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Err(invalid("artifact is empty"));
    }
    if bytes.len() > MAX_ARTIFACT {
        return Err(invalid(format!(
            "artifact is {} bytes, more than the {MAX_ARTIFACT}-byte limit",
            bytes.len()
        )));
    }
    Ok(())
}

fn encode_response(plan: PlanId, bytes: &[u8]) -> Vec<u8> {
    let artifact = litze::BlobId::of(bytes);
    let mut out = format!(
        "{RESPONSE_MAGIC} plan={plan} artifact={artifact} length={}\n",
        bytes.len()
    )
    .into_bytes();
    out.extend_from_slice(bytes);
    out
}

fn decode_response(response: &[u8], expected: PlanId) -> io::Result<Vec<u8>> {
    let window = response
        .get(..MAX_HEADER.min(response.len()))
        .unwrap_or(response);
    let Some(newline) = window.iter().position(|&b| b == b'\n') else {
        return Err(invalid(if response.is_empty() {
            "worker sent no response".to_owned()
        } else {
            "worker response has no header line".to_owned()
        }));
    };
    let (Some(header), Some(body)) = (response.get(..newline), response.get(newline + 1..)) else {
        return Err(invalid("worker response is truncated"));
    };
    let header =
        std::str::from_utf8(header).map_err(|_| invalid("worker response header is not UTF-8"))?;
    let Some(fields) = header.strip_prefix(RESPONSE_MAGIC) else {
        return Err(invalid(format!(
            "worker speaks another protocol: expected `{RESPONSE_MAGIC}`, got {header:?}; \
             install a matching litze-ci on the worker"
        )));
    };
    let mut fields = fields.split(' ');
    if fields.next() != Some("") {
        return Err(invalid(format!(
            "worker speaks another protocol: expected `{RESPONSE_MAGIC}`, got {header:?}; \
             install a matching litze-ci on the worker"
        )));
    }
    let plan = field(fields.next(), "plan")?;
    let artifact = field(fields.next(), "artifact")?;
    let length = field(fields.next(), "length")?;
    if fields.next().is_some() {
        return Err(invalid("worker response header has extra fields"));
    }
    let plan: PlanId = plan
        .parse()
        .map_err(|_| invalid("worker response has an invalid plan id"))?;
    if plan != expected {
        return Err(invalid(format!(
            "worker answered for plan {plan}, not the requested plan {expected}"
        )));
    }
    let artifact: litze::BlobId = artifact
        .parse()
        .map_err(|_| invalid("worker response has an invalid artifact digest"))?;
    if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("worker response has an invalid length"));
    }
    let length: usize = length
        .parse()
        .map_err(|_| invalid("worker response length is out of range"))?;
    if length == 0 || length > MAX_ARTIFACT {
        return Err(invalid(format!(
            "worker announced a {length}-byte artifact; it must be 1 to {MAX_ARTIFACT} bytes"
        )));
    }
    if body.len() < length {
        return Err(invalid(format!(
            "worker response is truncated: {} of {length} artifact bytes",
            body.len()
        )));
    }
    if body.len() > length {
        return Err(invalid(
            "worker response has trailing bytes after the artifact",
        ));
    }
    if litze::BlobId::of(body) != artifact {
        return Err(invalid(
            "worker artifact bytes do not match the announced digest",
        ));
    }
    Ok(body.to_vec())
}

fn field<'a>(text: Option<&'a str>, name: &str) -> io::Result<&'a str> {
    text.and_then(|text| text.strip_prefix(name))
        .and_then(|text| text.strip_prefix('='))
        .ok_or_else(|| invalid(format!("worker response header lacks `{name}=`")))
}

fn ssh_command(alias: &str) -> Command {
    let mut command = Command::new("ssh");
    command.env_clear();
    for name in SSH_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .args(["-T", "-e", "none"])
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "RequestTTY=no",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "RemoteCommand=none",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ControlPersist=no",
            "-o",
            "ConnectTimeout=30",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=4",
        ])
        .arg(alias)
        .arg(REMOTE_COMMAND);
    command
}

/// Runs `command`, feeds it `request` and returns its standard output.
///
/// Standard input, output and error are served by separate threads so that
/// no pipe can fill and stall the exchange. Output is bounded; the process is
/// killed when it overflows or runs past `timeout`.
fn exchange(command: &mut Command, request: &[u8], timeout: Duration) -> io::Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::new(
                    error.kind(),
                    "cannot run `ssh`: install OpenSSH or put it on PATH",
                )
            } else {
                context(&error, "cannot start `ssh`")
            }
        })?;
    let result = thread::scope(|scope| {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let writer = scope.spawn(move || -> io::Result<()> {
            if let Some(mut stdin) = stdin {
                stdin.write_all(request)?;
            }
            Ok(())
        });
        let (done, ready) = mpsc::channel();
        let reader = scope.spawn(move || {
            let result = match stdout {
                Some(stdout) => read_limited(stdout, MAX_HEADER + MAX_ARTIFACT),
                None => Ok((Vec::new(), false)),
            };
            let _ = done.send(matches!(&result, Ok((_, false))));
            result
        });
        let diagnostics = scope.spawn(move || match stderr {
            Some(stderr) => crate::read_diagnostics(stderr, MAX_DIAGNOSTICS),
            None => Ok(String::new()),
        });
        let status = wait(&mut child, timeout, &ready);
        let written = writer.join();
        let output = reader.join();
        let diagnostics = diagnostics.join();
        (status, written, output, diagnostics)
    });
    let (status, written, output, diagnostics) = result;
    let status = status?;
    let diagnostics = match diagnostics {
        Ok(Ok(text)) => text.trim().to_owned(),
        _ => String::new(),
    };
    let (output, overflow) =
        output.map_err(|_| io::Error::other("worker output reader failed"))??;
    let with_diagnostics = |message: String| {
        if diagnostics.is_empty() {
            io::Error::other(message)
        } else {
            io::Error::other(format!("{message}: {diagnostics}"))
        }
    };
    if overflow {
        return Err(invalid(format!(
            "worker response is larger than the {}-byte limit",
            MAX_HEADER + MAX_ARTIFACT
        )));
    }
    match status {
        Outcome::TimedOut => {
            return Err(with_diagnostics(format!(
                "worker did not finish within {} seconds",
                timeout.as_secs()
            )));
        }
        Outcome::Exited(status) if !status.success() => {
            return Err(with_diagnostics(format!("worker failed ({status})")));
        }
        Outcome::Exited(_) => {}
    }
    match written {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(with_diagnostics(format!("cannot send plan: {error}"))),
        Err(_) => return Err(io::Error::other("worker input writer failed")),
    }
    Ok(output)
}

enum Outcome {
    Exited(ExitStatus),
    TimedOut,
}

/// Wake immediately on response EOF or overflow. A complete response
/// still requires a successful exit before the original deadline.
fn wait(child: &mut Child, timeout: Duration, ready: &mpsc::Receiver<bool>) -> io::Result<Outcome> {
    let deadline = Instant::now() + timeout;
    match ready.recv_timeout(timeout) {
        Ok(true) => {
            let grace = deadline.min(Instant::now() + Duration::from_secs(5));
            while Instant::now() < grace {
                if let Some(status) = child.try_wait()? {
                    return Ok(Outcome::Exited(status));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            child.kill()?;
            return Ok(Outcome::Exited(child.wait()?));
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {}
    }
    child.kill()?;
    child.wait()?;
    Ok(Outcome::TimedOut)
}

/// Reads at most `limit` bytes and reports whether more were available.
/// Stops reading once the limit is passed so the sender sees a closed pipe.
fn read_limited(input: impl Read, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    input.take(cap).read_to_end(&mut bytes)?;
    let overflow = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, overflow))
}

fn read_bounded(input: impl Read, limit: usize, what: &str) -> io::Result<Vec<u8>> {
    let (bytes, overflow) = read_limited(input, limit)?;
    if overflow {
        return Err(invalid(format!(
            "{what} is larger than the {limit}-byte limit"
        )));
    }
    Ok(bytes)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn context(error: &io::Error, what: &str) -> io::Error {
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Result = io::Result<()>;

    fn plan(content: &str) -> io::Result<Plan> {
        let base = litze::Snapshot::new([("readme.txt", "base\n")]);
        let mut workspace = base.fork("ci");
        workspace.write("readme.txt", content);
        let candidate = litze::compose(&base, &[workspace.change()])
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        let recipe = crate::Recipe::File {
            path: "readme.txt".to_owned(),
            contains: vec!["hello".to_owned()],
            excludes: vec!["secret".to_owned()],
        };
        Plan::new(&candidate, recipe)
    }

    fn err<T: fmt::Debug>(result: io::Result<T>) -> io::Result<String> {
        match result {
            Ok(value) => Err(io::Error::other(format!(
                "expected an error, got {value:?}"
            ))),
            Err(error) => Ok(error.to_string()),
        }
    }

    fn serve_bytes(request: &[u8]) -> io::Result<Vec<u8>> {
        let mut output = Vec::new();
        serve(request, &mut output)?;
        Ok(output)
    }

    #[test]
    fn worker_round_trips_through_text_and_serde() -> Result {
        for text in ["local", "ssh:build-1", "ssh:ci.example.org", "ssh:a_b"] {
            let worker: Worker = text.parse()?;
            assert_eq!(worker.to_string(), text);
            let json = serde_json::to_string(&worker)?;
            assert_eq!(json, format!("\"{text}\""));
            let back: Worker = serde_json::from_str(&json)?;
            assert_eq!(back, worker);
        }
        Ok(())
    }

    #[test]
    fn worker_rejects_unsafe_endpoints() {
        for text in [
            "",
            "Local",
            "ssh",
            "ssh:",
            "ssh:-oProxyCommand=sh",
            "ssh:user@host",
            "ssh:host:22",
            "ssh:host cmd",
            "ssh:host;rm",
            "ssh:host\n",
            "ssh:hóst",
            "ssh:a/b",
            "tcp:host",
        ] {
            assert!(text.parse::<Worker>().is_err(), "{text:?} was accepted");
            assert!(
                serde_json::from_str::<Worker>(&format!("{text:?}")).is_err(),
                "{text:?} deserialized"
            );
        }
        let long = format!("ssh:{}", "a".repeat(MAX_ALIAS + 1));
        assert!(long.parse::<Worker>().is_err());
        assert!(
            format!("ssh:{}", "a".repeat(MAX_ALIAS))
                .parse::<Worker>()
                .is_ok()
        );
    }

    #[test]
    fn ssh_run_rechecks_a_constructed_alias() -> Result {
        let plan = plan("hello\n")?;
        let message = err(run(&plan, &Worker::Ssh("-oProxyCommand=x".to_owned())))?;
        assert!(message.contains("starts with `-`"), "{message}");
        Ok(())
    }

    #[test]
    fn ssh_command_is_fixed_and_hardened() {
        let command = ssh_command("build-1");
        assert_eq!(command.get_program(), "ssh");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args.iter().rev().take(2).collect::<Vec<_>>(),
            [REMOTE_COMMAND, "build-1"]
        );
        for option in [
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "RequestTTY=no",
            "PermitLocalCommand=no",
            "RemoteCommand=none",
            "ControlMaster=no",
            "ControlPath=none",
            "ControlPersist=no",
        ] {
            assert!(args.iter().any(|arg| arg == option), "missing {option}");
        }
        assert!(args.iter().any(|arg| arg == "-T"));
        for (name, _) in command.get_envs() {
            assert!(SSH_ENV.iter().any(|kept| name == *kept), "{name:?} kept");
        }
    }

    #[test]
    fn local_run_returns_tested_bytes() -> Result {
        let plan = plan("hello\n")?;
        let verified = run(&plan, &Worker::Local)?;
        assert_eq!(verified.plan(), plan.id());
        assert_eq!(verified.worker(), &Worker::Local);
        assert_eq!(verified.bytes(), b"hello\n");
        assert_eq!(verified.artifact(), litze::BlobId::of(b"hello\n"));
        assert!(format!("{verified:?}").contains("len: 6"));
        Ok(())
    }

    #[test]
    fn local_run_reports_failed_checks() -> Result {
        let plan = plan("goodbye\n")?;
        assert!(run(&plan, &Worker::Local).is_err());
        Ok(())
    }

    #[test]
    fn serve_answers_with_a_bound_response() -> Result {
        let plan = plan("hello\n")?;
        let response = serve_bytes(&plan.encode()?)?;
        let header = format!(
            "{RESPONSE_MAGIC} plan={} artifact={} length=6\n",
            plan.id(),
            litze::BlobId::of(b"hello\n")
        );
        assert!(response.starts_with(header.as_bytes()));
        assert_eq!(decode_response(&response, plan.id())?, b"hello\n");
        Ok(())
    }

    #[test]
    fn serve_writes_nothing_on_failure() -> Result {
        let mut output = Vec::new();
        assert!(serve(&b"not a plan"[..], &mut output).is_err());
        assert_eq!(output, b"");
        let failing = plan("goodbye\n")?;
        assert!(serve(&failing.encode()?[..], &mut output).is_err());
        assert_eq!(output, b"");
        Ok(())
    }

    #[test]
    fn serve_rejects_oversized_and_tampered_requests() -> Result {
        let oversized = io::repeat(b'{').take(u64::try_from(MAX_WIRE).unwrap_or(0) + 1);
        let message = err(serve(oversized, Vec::new()))?;
        assert!(message.contains("limit"), "{message}");

        let encoded = plan("hello\n")?.encode()?;
        let mut tampered = encoded.clone();
        if let Some(byte) = tampered.iter_mut().rev().find(|b| b.is_ascii_hexdigit()) {
            *byte = if *byte == b'0' { b'1' } else { b'0' };
        }
        assert_ne!(tampered, encoded);
        assert!(serve_bytes(&tampered).is_err());
        let half = encoded.get(..encoded.len() / 2).unwrap_or_default();
        assert!(serve_bytes(half).is_err());
        Ok(())
    }

    #[test]
    fn client_rejects_bad_responses() -> Result {
        let plan = plan("hello\n")?;
        let other = self::plan("hello, other\n")?;
        let good = serve_bytes(&plan.encode()?)?;
        let stale = serve_bytes(&other.encode()?)?;
        let digest = litze::BlobId::of(b"hello\n");
        let id = plan.id();

        let mut trailing = good.clone();
        trailing.push(b'x');
        let mut flipped = good.clone();
        if let Some(last) = flipped.last_mut() {
            *last ^= 1;
        }
        let short = good.get(..good.len() - 1).unwrap_or_default().to_vec();
        let headless = good.get(..20).unwrap_or_default().to_vec();
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (Vec::new(), "no response"),
            (b"hello\n".to_vec(), "another protocol"),
            (short, "truncated"),
            (headless, "no header"),
            (trailing, "trailing"),
            (flipped, "digest"),
            (stale, "not the requested plan"),
            (
                format!("litze-ci worker v2 plan={id} artifact={digest} length=6\nhello\n")
                    .into_bytes(),
                "another protocol",
            ),
            (
                format!("litze-ci worker v1x plan={id} artifact={digest} length=6\nhello\n")
                    .into_bytes(),
                "another protocol",
            ),
            (
                format!("{RESPONSE_MAGIC} plan={id} artifact={digest} length=+6\nhello\n")
                    .into_bytes(),
                "invalid length",
            ),
            (
                format!("{RESPONSE_MAGIC} plan={id} artifact={digest} length=0\n").into_bytes(),
                "1 to",
            ),
            (
                format!(
                    "{RESPONSE_MAGIC} plan={id} artifact={digest} length={}\n",
                    MAX_ARTIFACT + 1
                )
                .into_bytes(),
                "1 to",
            ),
            (
                format!("{RESPONSE_MAGIC} plan={id} length=6 artifact={digest}\nhello\n")
                    .into_bytes(),
                "lacks",
            ),
            (
                format!("{RESPONSE_MAGIC} plan={id} artifact={digest} length=6 x=1\nhello\n")
                    .into_bytes(),
                "extra",
            ),
            (
                format!("{RESPONSE_MAGIC} plan=zz artifact={digest} length=6\nhello\n")
                    .into_bytes(),
                "invalid plan",
            ),
            (
                format!("{}\nhello\n", "x".repeat(MAX_HEADER)).into_bytes(),
                "no header",
            ),
        ];
        for (response, expected) in cases {
            let message = err(decode_response(&response, id))?;
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?} for {:?}",
                String::from_utf8_lossy(&response)
            );
        }
        Ok(())
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn exchange_returns_stdout_and_consumes_stdin() -> Result {
        let output = exchange(&mut shell("cat"), b"ping", Duration::from_secs(10))?;
        assert_eq!(output, b"ping");
        Ok(())
    }

    #[test]
    fn exchange_does_not_deadlock_on_large_pipes() -> Result {
        // The worker writes lots of diagnostics before reading its input,
        // and the request is larger than any pipe buffer.
        let request = vec![b'a'; 4 * 1024 * 1024];
        let script = "set -e; head -c 1000000 /dev/zero >&2; wc -c";
        let output = exchange(&mut shell(script), &request, Duration::from_secs(30))?;
        assert_eq!(String::from_utf8_lossy(&output).trim(), "4194304");
        Ok(())
    }

    #[test]
    fn diagnostics_are_drained_even_after_the_retained_prefix() -> Result {
        let plan = plan("hello\n")?;
        let response = serve_bytes(&plan.encode()?)?;
        let mut command = shell("head -c 1000000 /dev/zero >&2 && cat");
        assert_eq!(
            exchange(&mut command, &response, Duration::from_secs(10))?,
            response
        );
        Ok(())
    }

    #[test]
    fn exchange_reports_failure_with_diagnostics() -> Result {
        let message = err(exchange(
            &mut shell("cat >/dev/null; echo 'plan rejected' >&2; exit 3"),
            b"x",
            Duration::from_secs(10),
        ))?;
        assert!(message.contains("worker failed"), "{message}");
        assert!(message.contains("plan rejected"), "{message}");
        Ok(())
    }

    #[test]
    fn exchange_rejects_oversized_output() -> Result {
        let limit = MAX_HEADER + MAX_ARTIFACT;
        let script = format!("head -c {} /dev/zero", limit + 1);
        let message = err(exchange(&mut shell(&script), b"", Duration::from_secs(30)))?;
        assert!(message.contains("limit"), "{message}");
        let endless = err(exchange(
            &mut shell("cat /dev/zero"),
            b"",
            Duration::from_secs(30),
        ))?;
        assert!(endless.contains("limit"), "{endless}");
        Ok(())
    }

    #[test]
    fn exchange_times_out() -> Result {
        let started = Instant::now();
        let message = err(exchange(
            &mut shell("exec sleep 30"),
            b"",
            Duration::from_millis(200),
        ))?;
        assert!(message.contains("did not finish"), "{message}");
        assert!(started.elapsed() < Duration::from_secs(10));
        Ok(())
    }

    #[test]
    fn exchange_survives_a_worker_that_ignores_input() -> Result {
        let request = vec![b'a'; 4 * 1024 * 1024];
        let message = err(exchange(
            &mut shell("exit 1"),
            &request,
            Duration::from_secs(10),
        ))?;
        assert!(message.contains("worker failed"), "{message}");
        Ok(())
    }

    #[test]
    fn exchange_reports_missing_program() -> Result {
        let mut command = Command::new("/nonexistent/litze-ssh");
        let message = err(exchange(&mut command, b"", Duration::from_secs(1)))?;
        assert!(message.contains("OpenSSH"), "{message}");
        Ok(())
    }

    #[test]
    fn exchange_to_serve_round_trips() -> Result {
        // A stand-in worker that replays what `litze-ci worker` answered.
        let plan = plan("hello\n")?;
        let response = serve_bytes(&plan.encode()?)?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("response");
        std::fs::write(&path, &response)?;
        let script = format!("cat >/dev/null; cat '{}'", path.display());
        let output = exchange(
            &mut shell(&script),
            &plan.encode()?,
            Duration::from_secs(10),
        )?;
        assert_eq!(decode_response(&output, plan.id())?, b"hello\n");
        Ok(())
    }
}
