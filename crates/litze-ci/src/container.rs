//! Run a container recipe with local rootless Podman.
//!
//! The recipe and the worker are trusted. These options keep a build
//! reproducible and away from host state. They are not a sandbox for hostile
//! code.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::read_diagnostics;
use litze::{Snapshot, View};

/// Where the snapshot appears inside both containers.
const SOURCE_MOUNT: &str = "/src";
/// Where the built artifact appears inside the test container.
const ARTIFACT_MOUNT: &str = "/artifact";
/// Size of the writable `/tmp` inside each container.
const TMP_BYTES: u64 = 256 * 1024 * 1024;
/// Host environment variables the Podman client itself may need. Nothing
/// reaches the containers, which receive no host environment.
const PODMAN_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CONTAINERS_CONF",
    "CONTAINERS_STORAGE_CONF",
    "CONTAINERS_REGISTRIES_CONF",
];

/// Time and size bounds for one recipe run.
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// Wall-clock limit for each container phase.
    phase: Duration,
    /// Wall-clock limit for `podman info` and `podman image inspect`.
    query: Duration,
    /// Largest accepted artifact.
    artifact: usize,
    /// Diagnostic bytes kept from each phase's standard error.
    diagnostics: usize,
}

impl Limits {
    const DEFAULT: Self = Self {
        phase: Duration::from_secs(30 * 60),
        query: Duration::from_secs(60),
        artifact: crate::MAX_ARTIFACT,
        diagnostics: 64 * 1024,
    };
}

/// Runs `plan`'s container recipe and returns the artifact its test approved.
pub(crate) fn execute(plan: &crate::Plan) -> io::Result<Vec<u8>> {
    if !cfg!(target_os = "linux") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "container recipes require a Linux worker",
        ));
    }
    match plan.recipe() {
        crate::Recipe::Container {
            image,
            platform,
            build,
            test,
        } => Job::new(image, platform, build, test)?.run(
            &Podman::default(),
            plan.snapshot(),
            &Limits::DEFAULT,
        ),
        crate::Recipe::File { .. } => Err(invalid(
            "container execution received a non-container recipe",
        )),
    }
}

/// A validated container recipe.
#[derive(Debug)]
struct Job<'a> {
    image: &'a str,
    os: &'a str,
    arch: &'a str,
    build: &'a [String],
    test: &'a [String],
}

impl<'a> Job<'a> {
    fn new(
        image: &'a str,
        platform: &'a str,
        build: &'a [String],
        test: &'a [String],
    ) -> io::Result<Self> {
        if image.len() != 64
            || !image
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(invalid(format!(
                "container image must be a 64-character lowercase hex local Podman image ID, got {image:?}; find it with `podman image inspect <name> --format '{{{{.Id}}}}'`"
            )));
        }
        let (os, arch) = match platform {
            "linux/amd64" => ("linux", "amd64"),
            "linux/arm64" => ("linux", "arm64"),
            other => {
                return Err(invalid(format!(
                    "container platform must be linux/amd64 or linux/arm64, got {other:?}"
                )));
            }
        };
        check_argv("build", build)?;
        check_argv("test", test)?;
        Ok(Self {
            image,
            os,
            arch,
            build,
            test,
        })
    }

    fn run(&self, podman: &Podman, snapshot: &Snapshot, limits: &Limits) -> io::Result<Vec<u8>> {
        podman.require_rootless(limits)?;
        podman.require_image(self, limits)?;

        let work = tempfile::Builder::new().prefix("litze-ci-").tempdir()?;
        fs::set_permissions(work.path(), fs::Permissions::from_mode(0o700))?;
        let source = work.path().join("src");
        stage(snapshot, &source)?;

        let built = podman.phase(
            "build",
            &self.args(&source, None, self.build, limits)?,
            Output::Keep(limits.artifact),
            limits,
        )?;
        let artifact = built.require_success("build")?;
        if artifact.is_empty() {
            return Err(invalid(
                "container build succeeded but wrote no artifact to standard output",
            ));
        }

        let out = work.path().join("out");
        DirBuilder::new().mode(0o755).create(&out)?;
        let artifact_path = out.join("artifact");
        write_new(&artifact_path, &artifact, 0o444)?;

        let tested = podman.phase(
            "test",
            &self.args(&source, Some(&artifact_path), self.test, limits)?,
            Output::Discard,
            limits,
        )?;
        tested.require_success("test")?;
        Ok(artifact)
    }

    /// The `podman run` arguments for one phase, without the program name.
    fn args(
        &self,
        source: &Path,
        artifact: Option<&Path>,
        argv: &[String],
        limits: &Limits,
    ) -> io::Result<Vec<OsString>> {
        let (program, rest) = argv
            .split_first()
            .ok_or_else(|| invalid("container command is empty"))?;
        let entrypoint = serde_json::to_string(&[program])?;
        let backstop = limits.phase.as_secs().saturating_add(30).max(1);
        let mut options: Vec<OsString> = [
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--no-hosts",
            "--read-only",
            "--read-only-tmpfs=false",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--http-proxy=false",
            "--image-volume=ignore",
            "--sdnotify=ignore",
            "--log-driver=none",
            "--attach=stdout",
            "--attach=stderr",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        options.push(format!("--timeout={backstop}").into());
        options.push(format!("--tmpfs=/tmp:rw,nosuid,nodev,size={TMP_BYTES}").into());
        options.push(bind(source, SOURCE_MOUNT)?.into());
        if let Some(artifact) = artifact {
            options.push(bind(artifact, ARTIFACT_MOUNT)?.into());
        }
        options.push(format!("--workdir={SOURCE_MOUNT}").into());
        options.push(format!("--entrypoint={entrypoint}").into());
        options.push(self.image.into());
        options.extend(rest.iter().map(OsString::from));
        Ok(options)
    }
}

fn check_argv(phase: &str, argv: &[String]) -> io::Result<()> {
    let program = argv
        .first()
        .ok_or_else(|| invalid(format!("container {phase} command must not be empty")))?;
    if !program.starts_with('/') {
        return Err(invalid(format!(
            "container {phase} program must be an absolute path inside the image, got {program:?}"
        )));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(invalid(format!(
            "container {phase} command must not contain NUL bytes"
        )));
    }
    Ok(())
}

/// A read-only bind mount option for Podman's comma-separated syntax.
fn bind(host: &Path, target: &str) -> io::Result<String> {
    let host = host.to_str().ok_or_else(|| {
        invalid(format!(
            "temporary path {} is not UTF-8; set TMPDIR to a plain path",
            host.display()
        ))
    })?;
    if host.contains([',', '=', '"', '\n']) {
        return Err(invalid(format!(
            "temporary path {host:?} contains characters Podman mounts cannot express; set TMPDIR to a plain path"
        )));
    }
    Ok(format!(
        "--mount=type=bind,source={host},target={target},readonly"
    ))
}

/// Writes every snapshot file under a new `root`, refusing unsafe paths.
fn stage(snapshot: &Snapshot, root: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o755).create(root)?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o755))?;
    for path in snapshot.paths() {
        let parts = safe_parts(path)?;
        let content = snapshot
            .read(path)
            .ok_or_else(|| invalid(format!("snapshot lost the content of {path:?}")))?;
        let (file, dirs) = parts
            .split_last()
            .ok_or_else(|| invalid(format!("snapshot path {path:?} is empty")))?;
        let mut dir = root.to_path_buf();
        for part in dirs {
            dir.push(part);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(collision(path)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    DirBuilder::new().mode(0o755).create(&dir)?;
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
                }
                Err(error) => return Err(error),
            }
        }
        let target = dir.join(file);
        write_new(&target, content, 0o644).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                collision(path)
            } else {
                error
            }
        })?;
    }
    Ok(())
}

/// The components of a safe relative snapshot path.
fn safe_parts(path: &str) -> io::Result<Vec<&str>> {
    let unsafe_path = |why: &str| invalid(format!("refusing snapshot path {path:?}: {why}"));
    if path.is_empty() {
        return Err(unsafe_path("it is empty"));
    }
    if path.starts_with('/') {
        return Err(unsafe_path("it is absolute"));
    }
    if path.contains('\\') {
        return Err(unsafe_path("it contains a backslash"));
    }
    if path.contains('\0') {
        return Err(unsafe_path("it contains a NUL byte"));
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        match *part {
            "" => return Err(unsafe_path("it has an empty component")),
            "." | ".." => return Err(unsafe_path("it has a `.` or `..` component")),
            _ => {}
        }
    }
    Ok(parts)
}

fn collision(path: &str) -> io::Error {
    invalid(format!(
        "snapshot path {path:?} collides with another path used both as a file and a directory"
    ))
}

fn write_new(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(content)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// What to do with a phase's standard output.
#[derive(Clone, Copy, Debug)]
enum Output {
    /// Keep up to this many bytes; more fails the phase.
    Keep(usize),
    /// Read and drop everything.
    Discard,
}

/// The result of one finished Podman process.
#[derive(Debug)]
struct Finished {
    status: ExitStatus,
    stdout: Vec<u8>,
    diagnostics: String,
}

impl Finished {
    fn require_success(self, phase: &str) -> io::Result<Vec<u8>> {
        if self.status.success() {
            Ok(self.stdout)
        } else {
            Err(io::Error::other(format!(
                "container {phase} failed with {}{}",
                self.status,
                describe(&self.diagnostics)
            )))
        }
    }
}

fn describe(diagnostics: &str) -> String {
    let trimmed = diagnostics.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("; standard error:\n{trimmed}")
    }
}

/// The Podman client and the environment it runs with.
#[derive(Debug)]
struct Podman {
    program: OsString,
    env: Vec<(OsString, OsString)>,
}

impl Default for Podman {
    fn default() -> Self {
        Self {
            program: "podman".into(),
            env: podman_env(std::env::vars_os()),
        }
    }
}

fn podman_env(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    vars.filter(|(key, _)| PODMAN_ENV.iter().any(|keep| OsStr::new(keep) == key))
        .collect()
}

impl Podman {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }

    fn spawn(&self, args: &[OsString]) -> io::Result<Child> {
        self.command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "container recipes need rootless Podman, but {:?} was not found on PATH; install Podman or use a worker that has it",
                            self.program
                        ),
                    )
                } else {
                    io::Error::new(
                        error.kind(),
                        format!("could not start {:?}: {error}", self.program),
                    )
                }
            })
    }

    fn query(&self, what: &str, args: &[&str], limits: &Limits) -> io::Result<String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let finished = self.run(None, &args, Output::Keep(64 * 1024), limits.query, limits)?;
        let stdout = finished.require_success(what)?;
        String::from_utf8(stdout)
            .map_err(|_| invalid(format!("podman {what} printed non-UTF-8 output")))
    }

    fn require_rootless(&self, limits: &Limits) -> io::Result<()> {
        let rootless = self.query(
            "info",
            &["info", "--format", "{{.Host.Security.Rootless}}"],
            limits,
        )?;
        if rootless.trim() == "true" {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "container recipes run only with rootless Podman; run litze-ci as an unprivileged user",
            ))
        }
    }

    fn require_image(&self, job: &Job<'_>, limits: &Limits) -> io::Result<()> {
        let found = self
            .query(
                "image inspect",
                &[
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}} {{.Os}} {{.Architecture}}",
                    job.image,
                ],
                limits,
            )
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "image {} is not available locally (litze-ci never pulls); load it with `podman pull` or `podman load` first: {error}",
                        job.image
                    ),
                )
            })?;
        let mut fields = found.split_whitespace();
        let (id, os, arch) = (fields.next(), fields.next(), fields.next());
        if id != Some(job.image) || fields.next().is_some() {
            return Err(invalid(format!(
                "podman resolved image {} to {found:?} instead of that exact ID",
                job.image
            )));
        }
        if os != Some(job.os) || arch != Some(job.arch) {
            return Err(invalid(format!(
                "image {} is {}/{}, but the recipe requires {}/{}",
                job.image,
                os.unwrap_or("?"),
                arch.unwrap_or("?"),
                job.os,
                job.arch
            )));
        }
        Ok(())
    }

    /// Runs one container phase under a unique name, removing the container
    /// if the client stops early.
    fn phase(
        &self,
        phase: &str,
        run_args: &[OsString],
        output: Output,
        limits: &Limits,
    ) -> io::Result<Finished> {
        let name = container_name(phase);
        let mut args = Vec::with_capacity(run_args.len().saturating_add(1));
        let mut rest = run_args.iter();
        // Insert the name right after `run` so it precedes the image.
        args.extend(rest.next().cloned());
        args.push(OsString::from(format!("--name={name}")));
        args.extend(rest.cloned());
        self.run(Some(&name), &args, output, limits.phase, limits)
            .map_err(|error| io::Error::new(error.kind(), format!("container {phase}: {error}")))
    }

    fn run(
        &self,
        container: Option<&str>,
        args: &[OsString],
        output: Output,
        timeout: Duration,
        limits: &Limits,
    ) -> io::Result<Finished> {
        let mut child = self.spawn(args)?;
        let mut guard = Cleanup {
            podman: self,
            container,
        };
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("podman standard output was not captured"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("podman standard error was not captured"))?;
        let overflow = AtomicBool::new(false);
        let started = Instant::now();

        let (status, stdout, diagnostics) = thread::scope(|scope| {
            let out = scope.spawn(|| read_output(stdout, output, &overflow));
            let err = scope.spawn(|| read_diagnostics(stderr, limits.diagnostics));
            let waited = wait(&mut child, started, timeout, &overflow);
            // A surviving container can keep the output pipes open.
            // Stop it before waiting for either reader to see EOF.
            if !matches!(&waited, Ok(Waited::Exited(status)) if status.success()) {
                guard.remove();
            }
            let stdout = out
                .join()
                .map_err(|_| io::Error::other("standard output reader stopped unexpectedly"))?;
            let diagnostics = err
                .join()
                .map_err(|_| io::Error::other("standard error reader stopped unexpectedly"))?;
            io::Result::Ok((waited, stdout, diagnostics))
        })?;
        let diagnostics = diagnostics?;
        match status? {
            Waited::Exited(status) => {
                let stdout = stdout?;
                guard.container = None;
                Ok(Finished {
                    status,
                    stdout,
                    diagnostics,
                })
            }
            Waited::TimedOut => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "stopped after {} seconds{}",
                    timeout.as_secs(),
                    describe(&diagnostics)
                ),
            )),
            Waited::Overflow => Err(invalid(match output {
                Output::Keep(limit) => format!(
                    "standard output exceeded {limit} bytes{}",
                    describe(&diagnostics)
                ),
                Output::Discard => "standard output overflowed".to_owned(),
            })),
        }
    }
}

#[derive(Debug)]
enum Waited {
    Exited(ExitStatus),
    TimedOut,
    Overflow,
}

fn wait(
    child: &mut Child,
    started: Instant,
    timeout: Duration,
    overflow: &AtomicBool,
) -> io::Result<Waited> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(if overflow.load(Ordering::SeqCst) {
                Waited::Overflow
            } else {
                Waited::Exited(status)
            });
        }
        let stop = if overflow.load(Ordering::SeqCst) {
            Some(Waited::Overflow)
        } else if started.elapsed() >= timeout {
            Some(Waited::TimedOut)
        } else {
            None
        };
        if let Some(stop) = stop {
            // The process may have exited in between; either way reap it.
            let _ = child.kill();
            child.wait()?;
            return Ok(stop);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn read_output(mut pipe: impl Read, output: Output, overflow: &AtomicBool) -> io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = match pipe.read(&mut buffer) {
            Ok(0) => return Ok(kept),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if let Output::Keep(limit) = output {
            let chunk = buffer.get(..read).unwrap_or_default();
            if kept.len().saturating_add(chunk.len()) > limit {
                overflow.store(true, Ordering::SeqCst);
                // The client may have exited before we drained the pipe.
                // Never return the prefix, even if wait() already saw success.
                return Err(invalid(format!("standard output exceeded {limit} bytes")));
            }
            kept.extend_from_slice(chunk);
        }
    }
}

/// Force-removes a named container unless the run finished normally.
struct Cleanup<'a> {
    podman: &'a Podman,
    container: Option<&'a str>,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        self.remove();
    }
}

impl Cleanup<'_> {
    fn remove(&mut self) {
        if let Some(name) = self.container.take() {
            let _ = self
                .podman
                .command()
                .args(["rm", "--force", "--ignore", "--time=0", name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn container_name(phase: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"litze-ci container name");
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(format!("{:?}", thread::current().id()).as_bytes());
    hasher.update(phase.as_bytes());
    let hex = hasher.finalize().to_hex();
    format!("litze-ci-{phase}-{}", hex.get(..20).unwrap_or_default())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;

    const IMAGE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn accepts_a_valid_recipe() {
        let build = argv(&["/bin/sh", "-c", "cat a"]);
        let test = argv(&["/bin/true"]);
        let job = Job::new(IMAGE, "linux/arm64", &build, &test).unwrap();
        assert_eq!((job.os, job.arch), ("linux", "arm64"));
    }

    #[test]
    fn rejects_invalid_images_platforms_and_commands() {
        let ok = argv(&["/bin/true"]);
        for image in [
            "",
            "alpine:3.22",
            &IMAGE.to_uppercase(),
            &IMAGE[..63],
            &format!("{IMAGE}0"),
        ] {
            assert!(Job::new(image, "linux/amd64", &ok, &ok).is_err(), "{image}");
        }
        for platform in ["", "linux", "linux/arm", "darwin/arm64", "linux/amd64/v2"] {
            assert!(Job::new(IMAGE, platform, &ok, &ok).is_err(), "{platform}");
        }
        for bad in [
            argv(&[]),
            argv(&["sh", "-c", "true"]),
            argv(&["/bin/sh", "a\0b"]),
            argv(&["/bin\0/sh"]),
        ] {
            assert!(Job::new(IMAGE, "linux/amd64", &bad, &ok).is_err());
            assert!(Job::new(IMAGE, "linux/amd64", &ok, &bad).is_err());
        }
    }

    #[test]
    fn build_arguments_isolate_the_container() {
        let build = argv(&["/bin/sh", "-c", "echo hi"]);
        let test = argv(&["/bin/true"]);
        let job = Job::new(IMAGE, "linux/amd64", &build, &test).unwrap();
        let args = strings(
            &job.args(Path::new("/tmp/w/src"), None, job.build, &Limits::DEFAULT)
                .unwrap(),
        );
        for flag in [
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--read-only-tmpfs=false",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--http-proxy=false",
            "--image-volume=ignore",
            "--mount=type=bind,source=/tmp/w/src,target=/src,readonly",
            "--workdir=/src",
            "--entrypoint=[\"/bin/sh\"]",
        ] {
            assert!(args.iter().any(|arg| arg == flag), "missing {flag}");
        }
        assert_eq!(args.first().map(String::as_str), Some("run"));
        assert!(!args.iter().any(|arg| arg.contains("/artifact")));
        assert!(!args.iter().any(|arg| {
            arg.starts_with("--env")
                || arg.starts_with("-e")
                || arg.starts_with("--volume")
                || arg == "-i"
                || arg == "--interactive"
                || arg == "-t"
                || arg == "--tty"
                || arg == "--privileged"
        }));
        // The image ends the options and the remaining argv follows verbatim.
        let image = args.iter().position(|arg| arg == IMAGE).unwrap();
        assert_eq!(args.get(image + 1..).unwrap(), ["-c", "echo hi"]);
    }

    #[test]
    fn test_arguments_mount_the_artifact_read_only() {
        let build = argv(&["/bin/true"]);
        let test = argv(&["/usr/bin/check", "--strict"]);
        let job = Job::new(IMAGE, "linux/amd64", &build, &test).unwrap();
        let args = strings(
            &job.args(
                Path::new("/tmp/w/src"),
                Some(Path::new("/tmp/w/out/artifact")),
                job.test,
                &Limits::DEFAULT,
            )
            .unwrap(),
        );
        assert!(
            args.iter().any(|arg| arg
                == "--mount=type=bind,source=/tmp/w/out/artifact,target=/artifact,readonly")
        );
        assert!(
            args.iter()
                .any(|arg| arg == "--entrypoint=[\"/usr/bin/check\"]")
        );
        assert_eq!(args.last().map(String::as_str), Some("--strict"));
    }

    #[test]
    fn mount_paths_podman_cannot_express_are_refused() {
        assert!(bind(Path::new("/tmp/a,b"), "/src").is_err());
        assert!(bind(Path::new("/tmp/a=b"), "/src").is_err());
    }

    #[test]
    fn phase_names_follow_run() {
        let names = [container_name("build"), container_name("build")];
        assert_ne!(names.first(), names.get(1));
        assert!(names.iter().all(|name| name.starts_with("litze-ci-build-")));
    }

    #[test]
    fn podman_gets_only_its_own_environment() {
        let vars = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/u"),
            ("XDG_RUNTIME_DIR", "/run/user/1"),
            ("HTTP_PROXY", "http://proxy"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("NOTIFY_SOCKET", "/run/notify"),
            ("CONTAINER_HOST", "ssh://elsewhere"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let kept: Vec<String> = podman_env(vars.into_iter())
            .into_iter()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, ["PATH", "HOME", "XDG_RUNTIME_DIR"]);
    }

    #[test]
    fn stages_exact_files_privately() {
        let snapshot = Snapshot::new([
            ("README.md", b"hello".as_slice()),
            ("src/main.rs", b"fn main() {}".as_slice()),
            ("src/deep/x.bin", &[0, 1, 2, 255]),
        ]);
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("src");
        stage(&snapshot, &root).unwrap();
        assert_eq!(fs::read(root.join("README.md")).unwrap(), b"hello");
        assert_eq!(
            fs::read(root.join("src/deep/x.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        let mode = fs::metadata(root.join("src/main.rs"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        let mut names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["README.md", "src"]);
    }

    #[test]
    fn refuses_unsafe_snapshot_paths() {
        for path in [
            "",
            "/etc/passwd",
            "../escape",
            "a/../b",
            "./a",
            "a/./b",
            "a//b",
            "a/",
            "a\\b",
            "a\0b",
        ] {
            let snapshot = Snapshot::new([(path, b"x".as_slice())]);
            let work = tempfile::tempdir().unwrap();
            let error = stage(&snapshot, &work.path().join("src")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path:?}");
            assert!(!work.path().join("escape").exists());
        }
    }

    #[test]
    fn refuses_file_and_directory_collisions() {
        let snapshot = Snapshot::new([("a", b"file".as_slice()), ("a/b", b"nested".as_slice())]);
        let work = tempfile::tempdir().unwrap();
        let error = stage(&snapshot, &work.path().join("src")).unwrap_err();
        assert!(error.to_string().contains("collides"), "{error}");
    }

    #[test]
    fn missing_podman_is_an_actionable_error() {
        let podman = Podman {
            program: "/nonexistent/litze-ci-podman".into(),
            env: Vec::new(),
        };
        let error = podman.require_rootless(&Limits::DEFAULT).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("rootless Podman"), "{error}");
    }

    #[test]
    fn bounded_readers_stop_and_truncate() {
        let overflow = AtomicBool::new(false);
        // Even if wait() has already returned success, the reader must
        // reject one extra byte arriving after a full valid prefix.
        let input = (&[7_u8; 10][..]).chain(&b"x"[..]);
        let error = read_output(input, Output::Keep(10), &overflow).unwrap_err();
        assert!(overflow.load(Ordering::SeqCst));
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);

        let overflow = AtomicBool::new(false);
        let kept = read_output(&[7_u8; 10][..], Output::Keep(10), &overflow).unwrap();
        assert!(!overflow.load(Ordering::SeqCst));
        assert_eq!(kept.len(), 10);

        let text = read_diagnostics(&b"abcdefgh"[..], 3).unwrap();
        assert_eq!(text, "abc\n[standard error truncated]");
    }

    #[test]
    fn failed_client_removes_the_container_before_joining_readers() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("client");
        // A helper retains the output pipe until removal. A bounded fallback
        // lets the test report an ordering regression without hanging CI.
        fs::write(
            &program,
            r#"#!/bin/sh
cd "${0%/*}" || exit 1
if [ "$1" = rm ]; then
    echo "$5" > removed
    exit 0
fi
(
    i=0
    while [ ! -f removed ] && [ "$i" -lt 200 ]; do
        sleep 0.01
        i=$((i + 1))
    done
    if [ -f removed ]; then printf cleaned; else printf late; fi
) &
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let podman = Podman {
            program: program.into(),
            env: Vec::new(),
        };
        let result = podman
            .run(
                Some("litze-test"),
                &[],
                Output::Keep(32),
                Duration::from_secs(5),
                &Limits::DEFAULT,
            )
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(result.stdout, b"cleaned");
        assert_eq!(
            fs::read_to_string(dir.path().join("removed"))
                .unwrap()
                .trim(),
            "litze-test"
        );
    }

    /// Real Podman tests. They run only when `LITZE_CI_IMAGE` names a local
    /// image (tag or ID) with `/bin/sh`, such as `alpine:3.22`. Nothing is
    /// pulled.
    #[cfg(target_os = "linux")]
    mod podman {
        use super::*;

        fn image() -> (String, String) {
            let name = std::env::var("LITZE_CI_IMAGE")
                .expect("set LITZE_CI_IMAGE to a local Alpine image");
            let out = Command::new("podman")
                .args([
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}} {{.Os}}/{{.Architecture}}",
                    &name,
                ])
                .output()
                .expect("run podman image inspect");
            assert!(
                out.status.success(),
                "LITZE_CI_IMAGE={name} is not a local image"
            );
            let text = String::from_utf8(out.stdout).unwrap();
            let mut fields = text.split_whitespace();
            (
                fields.next().unwrap().to_owned(),
                fields.next().unwrap().to_owned(),
            )
        }

        fn sh(script: &str) -> Vec<String> {
            argv(&["/bin/sh", "-c", script])
        }

        fn run_with(
            build: &str,
            test: &str,
            snapshot: &Snapshot,
            limits: &Limits,
        ) -> io::Result<Vec<u8>> {
            let (id, platform) = image();
            let (build, test) = (sh(build), sh(test));
            let job = Job::new(&id, &platform, &build, &test).unwrap();
            job.run(&Podman::default(), snapshot, limits)
        }

        fn run(build: &str, test: &str) -> io::Result<Vec<u8>> {
            let snapshot = Snapshot::new([
                ("hello.txt", b"hello\n".as_slice()),
                ("dir/data.bin", &[0, 1, 2, 3]),
            ]);
            run_with(build, test, &snapshot, &Limits::DEFAULT)
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn tested_artifact_is_returned_exactly() {
            let result = run(
                "cat hello.txt dir/data.bin",
                "test \"$(cat /src/hello.txt)\" = hello && printf 'hello\\n\\000\\001\\002\\003' | cmp -s /artifact -",
            );
            assert_eq!(result.unwrap(), b"hello\n\0\x01\x02\x03");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn containers_are_isolated_from_host_state() {
            let result = run(
                "set -e; \
                 ! touch /src/new 2>/dev/null; \
                 ! touch /etc/new 2>/dev/null; \
                 touch /tmp/scratch; \
                 [ \"$(pwd)\" = /src ]; \
                 [ ! -e /sys/class/net/eth0 ]; \
                 ! env | grep -q -e CARGO -e LITZE -e PROXY -e SSH_AUTH; \
                 ! read -r line; \
                 echo isolated",
                "set -e; ! touch /artifact 2>/dev/null; ! touch /src/new 2>/dev/null; grep -qx isolated /artifact",
            );
            assert_eq!(result.unwrap(), b"isolated\n");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn failing_build_reports_diagnostics() {
            let result = run("echo partial; echo broken >&2; exit 3", "true");
            let error = result.unwrap_err().to_string();
            assert!(error.contains("container build failed"), "{error}");
            assert!(error.contains("broken"), "{error}");
            assert!(!error.contains("partial"), "{error}");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn failing_test_rejects_the_artifact() {
            let result = run("echo candidate", "echo rejected >&2; exit 1");
            let error = result.unwrap_err().to_string();
            assert!(error.contains("container test failed"), "{error}");
            assert!(error.contains("rejected"), "{error}");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn empty_artifact_is_refused() {
            let result = run("true", "true");
            assert!(result.unwrap_err().to_string().contains("no artifact"));
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn oversized_artifact_is_refused() {
            let limits = Limits {
                artifact: 1024,
                ..Limits::DEFAULT
            };
            let result = run_with(
                "head -c 1000000 /dev/zero",
                "true",
                &Snapshot::new([("a", b"a".as_slice())]),
                &limits,
            );
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("exceeded 1024 bytes")
            );
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn slow_phase_times_out_and_is_removed() {
            let limits = Limits {
                phase: Duration::from_secs(2),
                ..Limits::DEFAULT
            };
            let started = Instant::now();
            let result = run_with(
                "sleep 60; echo late",
                "true",
                &Snapshot::new([("a", b"a".as_slice())]),
                &limits,
            );
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
            assert!(started.elapsed() < Duration::from_secs(30));
            let listed = Command::new("podman")
                .args([
                    "ps",
                    "--all",
                    "--filter",
                    "name=litze-ci-build-",
                    "--format",
                    "{{.Names}} {{.Command}}",
                ])
                .output()
                .unwrap();
            let listed = String::from_utf8_lossy(&listed.stdout);
            assert!(!listed.contains("sleep 60; echo late"), "{listed}");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn missing_image_is_not_pulled() {
            let (_, platform) = image();
            let missing = "f".repeat(64);
            let ok = argv(&["/bin/true"]);
            let job = Job::new(&missing, &platform, &ok, &ok).unwrap();
            let snapshot = Snapshot::new([("a", b"a".as_slice())]);
            let error = job
                .run(&Podman::default(), &snapshot, &Limits::DEFAULT)
                .unwrap_err()
                .to_string();
            assert!(error.contains("never pulls"), "{error}");
        }

        #[test]
        #[ignore = "requires Linux, rootless Podman and LITZE_CI_IMAGE"]
        fn wrong_platform_is_refused() {
            let (id, platform) = image();
            let other = if platform == "linux/amd64" {
                "linux/arm64"
            } else {
                "linux/amd64"
            };
            let ok = argv(&["/bin/true"]);
            let job = Job::new(&id, other, &ok, &ok).unwrap();
            let snapshot = Snapshot::new([("a", b"a".as_slice())]);
            let error = job
                .run(&Podman::default(), &snapshot, &Limits::DEFAULT)
                .unwrap_err()
                .to_string();
            assert!(error.contains("but the recipe requires"), "{error}");
        }
    }
}
