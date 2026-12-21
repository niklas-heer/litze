//! Changes one path of the checkout so that a crash leaves it either at its
//! old or its new state, never in between.
//!
//! A new or edited file is written in full to a temporary file in the same
//! directory, flushed with its final mode, then renamed over the target. A
//! deleted file is removed. Each step syncs its directory so the journal
//! never runs ahead of the disk.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use super::super::File;
use super::journal::sync_dir;

/// Replaces `path` with `file` through the temporary file `temp`.
pub(super) fn write(repo: &Path, path: &str, temp: &str, file: &File) -> io::Result<()> {
    let target = repo.join(path);
    let staged = repo.join(temp);
    if let Some(parent) = target.parent() {
        create_parents(repo, parent)?;
    }
    let out = open_new(&staged, file.executable)?;
    let written = write_temp(out, file).and_then(|()| checkpoint());
    if let Err(err) = written {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    if let Err(err) = fs::rename(&staged, &target) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    sync_parent(&target)?;
    checkpoint()
}

/// Removes `path`.
pub(super) fn delete(repo: &Path, path: &str) -> io::Result<()> {
    let target = repo.join(path);
    fs::remove_file(&target)?;
    sync_parent(&target)?;
    checkpoint()
}

/// Removes a leftover temporary file from an interrupted apply.
pub(super) fn remove_temp(repo: &Path, temp: &str) -> io::Result<()> {
    let staged = repo.join(temp);
    fs::remove_file(&staged)?;
    sync_parent(&staged)
}

/// Removes directories that deleting `path` left empty, like `git apply`.
pub(super) fn prune(repo: &Path, path: &str) {
    let mut dir = repo.join(path);
    while dir.pop() && dir != repo && dir.starts_with(repo) {
        // Fails, and stops, at the first directory that is not empty.
        if fs::remove_dir(&dir).is_err() {
            break;
        }
        if let Some(parent) = dir.parent() {
            let _ = sync_dir(parent);
        }
    }
}

/// Creates missing parent directories one by one, syncing each new entry.
fn create_parents(repo: &Path, parent: &Path) -> io::Result<()> {
    let relative = parent.strip_prefix(repo).map_err(io::Error::other)?;
    let mut dir = repo.to_path_buf();
    for part in relative.components() {
        let above = dir.clone();
        dir.push(part);
        match fs::create_dir(&dir) {
            Ok(()) => sync_dir(&above)?,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&dir)?.is_dir() {
                    return Err(io::Error::other(format!(
                        "{} is not a plain directory",
                        dir.strip_prefix(repo).unwrap_or(&dir).display()
                    )));
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn write_temp(mut out: fs::File, file: &File) -> io::Result<()> {
    out.write_all(&file.bytes)?;
    set_mode(&out, file.executable)?;
    out.sync_all()
}

/// Creates the file with Git's modes, 0666 or 0777, limited by the umask.
#[cfg(unix)]
fn open_new(path: &Path, executable: bool) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o777 } else { 0o666 })
        .open(path)
}

#[cfg(not(unix))]
fn open_new(path: &Path, _executable: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Makes sure the owner's executable bit is right even under an unusual umask.
#[cfg(unix)]
fn set_mode(file: &fs::File, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode();
    if (mode & 0o100 != 0) == executable {
        return Ok(());
    }
    let mode = if executable {
        mode | 0o100
    } else {
        mode & !0o111
    };
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_file: &fs::File, _executable: bool) -> io::Result<()> {
    Ok(())
}

fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) => sync_dir(parent),
        None => Ok(()),
    }
}

/// A point where the process may die: after the journal is saved, after a
/// temporary file is complete, after each rename or removal and after the
/// result is verified. Only test builds can act on it.
#[cfg(not(test))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn checkpoint() -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
pub(super) use hooks::checkpoint;

/// Test-only fault injection. Nothing here exists in a release binary.
#[cfg(test)]
pub(super) mod hooks {
    use std::cell::Cell;
    use std::io;

    /// Environment variable read only by test builds: kill this process at
    /// the checkpoint with that number, counted from zero.
    pub(in super::super) const KILL_AT: &str = "LITZE_TEST_KILL_AT";

    thread_local! {
        static SEEN: Cell<usize> = const { Cell::new(0) };
        static FAIL_AT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Makes the checkpoint with number `at` on this thread return an error.
    pub(in super::super) fn fail_at(at: Option<usize>) {
        SEEN.with(|seen| seen.set(0));
        FAIL_AT.with(|fail| fail.set(at));
    }

    pub(in super::super) fn checkpoint() -> io::Result<()> {
        let number = SEEN.with(|seen| {
            let number = seen.get();
            seen.set(number + 1);
            number
        });
        if std::env::var(KILL_AT).ok().and_then(|at| at.parse().ok()) == Some(number) {
            kill();
        }
        if FAIL_AT.with(Cell::get) == Some(number) {
            return Err(io::Error::other(format!(
                "injected failure at checkpoint {number}"
            )));
        }
        Ok(())
    }

    /// Dies like a killed process: no unwinding, no cleanup, no core dump.
    fn kill() -> ! {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &std::process::id().to_string()])
            .status();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}
