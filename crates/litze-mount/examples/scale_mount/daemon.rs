//! Mount daemons and the scratch directory that holds their mountpoints.
//!
//! Every external command runs under a deadline. Teardown checks both the
//! `fusermount3 -u` status and the daemon's exit status. Cleanup never
//! removes a directory tree while a mountpoint inside it is still live.

use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::Result;

/// How long a daemon may take to load its workspace and mount.
const MOUNT_DEADLINE: Duration = Duration::from_secs(120);
/// How long `fusermount3` may take.
const UNMOUNT_DEADLINE: Duration = Duration::from_secs(10);
/// How long a daemon may take to persist and exit after an unmount.
const EXIT_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(1);

/// Waits for `child` until `deadline`, then kills it.
fn wait(child: &mut Child, deadline: Duration, what: &str) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{what} did not finish in {deadline:?}").into());
        }
        std::thread::sleep(POLL);
    }
}

/// Runs a command without input or output under a deadline.
pub fn run(program: &str, args: &[&OsStr], deadline: Duration) -> Result<ExitStatus> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("starting {program}: {e}"))?;
    wait(&mut child, deadline, program)
}

/// Runs `program` under a deadline and returns its short standard output.
pub fn output(program: &Path, args: &[&OsStr], deadline: Duration) -> Result<String> {
    use std::io::Read;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    // Pin prints one short line. Enforce that bound while the child runs.
    let pipe = child.stdout.take().ok_or("no standard output")?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        pipe.take(257).read_to_string(&mut out)?;
        Ok::<_, io::Error>(out)
    });
    let status = wait(&mut child, deadline, "litze-mount")?;
    let out = reader.join().map_err(|_| "pin output reader failed")??;
    if out.len() > 256 {
        return Err("pin output too long".into());
    }
    if status.success() {
        Ok(out)
    } else {
        Err(format!("litze-mount failed: {status}").into())
    }
}

fn fusermount(flag: &str, dir: &Path) -> Result<()> {
    let status = run(
        "fusermount3",
        &[OsStr::new(flag), dir.as_os_str()],
        UNMOUNT_DEADLINE,
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("fusermount3 {flag} failed: {status}").into())
    }
}

/// Whether `dir` is a live mountpoint. A directory that cannot be inspected,
/// such as a disconnected FUSE mount, counts as live.
pub fn mounted(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return true;
    };
    match (std::fs::metadata(dir), std::fs::metadata(parent)) {
        (Ok(inner), Ok(outer)) => inner.dev() != outer.dev(),
        (Err(e), _) if e.kind() == ErrorKind::NotFound => false,
        _ => true,
    }
}

/// A running `litze-mount mount` daemon.
pub struct Mount {
    dir: PathBuf,
    child: Option<Child>,
}

impl Mount {
    /// Starts `cli mount STATE CACHE ORIGIN DIR` and returns once the kernel
    /// serves `dir`, with the time that took.
    pub fn start(
        cli: &Path,
        state: &Path,
        cache: &Path,
        origin: &OsStr,
        dir: &Path,
    ) -> Result<(Self, Duration)> {
        idle(dir)?;
        let device = std::fs::metadata(dir)?.dev();
        let start = Instant::now();
        let child = Command::new(cli)
            .arg("mount")
            .args([
                state.as_os_str(),
                cache.as_os_str(),
                origin,
                dir.as_os_str(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut mount = Self {
            dir: dir.to_path_buf(),
            child: Some(child),
        };
        loop {
            let ready = std::fs::metadata(dir)?.dev() != device;
            let child = mount.child.as_mut().ok_or("mount daemon missing")?;
            if let Some(status) = child.try_wait()? {
                mount.child = None;
                return Err(format!("mount daemon exited early: {status}").into());
            }
            if ready {
                return Ok((mount, start.elapsed()));
            }
            if start.elapsed() >= MOUNT_DEADLINE {
                return Err(format!("mount not ready in {MOUNT_DEADLINE:?}").into());
            }
            std::thread::sleep(POLL);
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Unmounts and requires both the unmount and the daemon to succeed.
    pub fn stop(mut self) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let result = finish(&self.dir, &mut child);
        if result.is_err() {
            force_cleanup(&self.dir, &mut child);
        }
        result
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            force_cleanup(&self.dir, &mut child);
        }
    }
}

fn finish(dir: &Path, child: &mut Child) -> Result<()> {
    fusermount("-u", dir)?;
    let status = wait(child, EXIT_DEADLINE, "mount daemon")?;
    if !status.success() {
        return Err(format!("mount daemon failed: {status}").into());
    }
    if mounted(dir) {
        return Err("mountpoint still live after unmount".into());
    }
    Ok(())
}

/// Best effort: never panics, so it is safe while unwinding.
fn force_cleanup(dir: &Path, child: &mut Child) {
    let unmounted = fusermount("-u", dir).is_ok();
    if !unmounted {
        let _ = child.kill();
    }
    let _ = wait(child, EXIT_DEADLINE, "mount daemon");
    if !unmounted {
        // A killed daemon leaves a disconnected mount behind.
        let _ = fusermount("-uz", dir);
    }
}

/// A unique run directory. Removal first removes each mountpoint with a
/// non-recursive `remove_dir`, and refuses while any is live, so a recursive
/// removal can never reach into a mounted workspace.
pub struct Run {
    root: PathBuf,
    mountpoints: Vec<PathBuf>,
    removed: bool,
}

impl Run {
    pub fn create(parent: &Path) -> Result<Self> {
        std::fs::create_dir_all(parent)?;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root = parent.join(format!("scale-mount-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root)?;
        Ok(Self {
            root: std::fs::canonicalize(&root)?,
            mountpoints: Vec::new(),
            removed: false,
        })
    }

    pub fn dir(&self, name: &str) -> Result<PathBuf> {
        let path = self.root.join(name);
        std::fs::create_dir(&path)?;
        Ok(path)
    }

    pub fn mountpoint(&mut self, name: &str) -> Result<PathBuf> {
        let path = self.dir(name)?;
        self.mountpoints.push(path.clone());
        Ok(path)
    }

    pub fn remove(mut self) -> Result<()> {
        self.release()
    }

    fn release(&mut self) -> Result<()> {
        if self.removed {
            return Ok(());
        }
        for dir in &self.mountpoints {
            if mounted(dir) {
                return Err("a mountpoint is still live".into());
            }
            match std::fs::remove_dir(dir) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        std::fs::remove_dir_all(&self.root)?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!(
                "scale_mount: left {} in place: {error}",
                self.root.display()
            );
        }
    }
}

/// Fails unless `dir` exists, is unmounted and empty.
pub fn idle(dir: &Path) -> Result<()> {
    if mounted(dir) {
        return Err("mountpoint still live".into());
    }
    if std::fs::read_dir(dir)?.next().is_some() {
        return Err(io::Error::new(ErrorKind::DirectoryNotEmpty, "mountpoint not empty").into());
    }
    Ok(())
}
